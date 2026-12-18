//! History window (780x520 searchable split view matching `HistoryView.swift`):
//! Today / Yesterday / Earlier day buckets, 6-clock horizontal bars + amber hatch
//! for approval waits, Replay in Dry-run, and TSV log export.

use super::controls::{
    InteractionState, ViewEvent, handle_text_char, handle_text_key, paint_card, paint_divider, paint_hatch_rect,
    paint_scrollbar, paint_secondary_button, paint_step_glyph, render_offscreen,
};
use super::model::{ActiveField, AppModel, UiCommand, format_clock_time};
use super::render::{D2DEngine, FRect, FontSpec, FontWeight, HitMap, IconKind, Painter, RenderSurface, TextAlign};
use super::store::{StepStatus, TaskRecord, day_bucket, format_duration};
use super::theme::{Palette, Rgba, font, radius};

pub const HISTORY_WIDTH: f32 = 780.0;
pub const HISTORY_HEIGHT: f32 = 520.0;
const SIDEBAR_WIDTH: f32 = 240.0;

const CLOCK_NAMES: [&str; 6] = ["See", "Send", "Think", "Act", "App", "Check"];

fn clock_colors(pal: &Palette) -> [Rgba; 6] {
    [
        pal.ink_subtle,
        pal.ink_subtle.with_alpha(0.5),
        pal.accent,
        pal.accent_hi.with_alpha(0.75),
        pal.sky,
        pal.sky.with_alpha(0.5),
    ]
}

pub fn paint_history(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    w: f32,
    h: f32,
    interaction: &mut InteractionState,
) {
    p.fill_rect(FRect::new(0.0, 0.0, w, h), pal.surface);
    p.fill_rect(FRect::new(0.0, 0.0, SIDEBAR_WIDTH, h), pal.canvas);
    p.draw_line(SIDEBAR_WIDTH, 0.0, SIDEBAR_WIDTH, h, pal.hairline_strong, 1.0, false);

    // Left sidebar: Search field
    let search_rect = FRect::new(12.0, 14.0, SIDEBAR_WIDTH - 24.0, 30.0);
    p.fill_rounded_rect(search_rect, radius::FIELD, pal.surface);
    p.stroke_rounded_rect(
        search_rect,
        radius::FIELD,
        if model.active_field == ActiveField::HistorySearch {
            pal.accent
        } else {
            pal.hairline_strong
        },
        if model.active_field == ActiveField::HistorySearch {
            1.5
        } else {
            0.8
        },
    );
    p.draw_icon(
        IconKind::Search,
        FRect::new(search_rect.x + 9.0, search_rect.y + 9.0, 12.0, 12.0),
        pal.ink_muted,
    );
    let q_shown = model.history_search.display_text();
    let q_spec = FontSpec::ui(font::BODY, FontWeight::Regular);
    let q_text_rect = FRect::new(search_rect.x + 27.0, search_rect.y, search_rect.w - 34.0, search_rect.h);
    if q_shown.is_empty() {
        p.draw_text(
            "Search tasks",
            q_text_rect,
            q_spec,
            pal.ink_subtle,
            TextAlign::Leading,
            true,
            false,
        );
    } else {
        p.draw_text(&q_shown, q_text_rect, q_spec, pal.ink, TextAlign::Leading, true, false);
    }
    if model.active_field == ActiveField::HistorySearch && interaction.caret_visible {
        let before: String = q_shown.chars().take(model.history_search.cursor_char).collect();
        let (tw, _) = p.engine.measure_text(&before, q_spec, 400.0, false);
        let cx = (q_text_rect.x + tw).min(q_text_rect.x + q_text_rect.w - 2.0);
        p.draw_line(
            cx,
            search_rect.y + 6.0,
            cx,
            search_rect.y + search_rect.h - 6.0,
            pal.accent,
            1.5,
            false,
        );
    }
    hits.push("field_hist_search", "", search_rect);

    let filtered = model.history.filter(&model.history_search.text);
    let selected = selected_task(&filtered, model.history_selection.as_deref());

    let buckets = ["Today", "Yesterday", "Earlier"];
    let mut sy = 56.0;
    for bucket in buckets {
        let rows: Vec<&&TaskRecord> = filtered
            .iter()
            .filter(|t| day_bucket(t.started_ms, model.now_ms) == bucket)
            .collect();
        if rows.is_empty() {
            continue;
        }
        p.draw_text(
            bucket,
            FRect::new(14.0, sy, SIDEBAR_WIDTH - 28.0, 18.0),
            FontSpec::ui(font::CAPTION, FontWeight::Semibold),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );
        sy += 20.0;
        for t in rows {
            if sy > h - 42.0 {
                break;
            }
            let rr = FRect::new(8.0, sy, SIDEBAR_WIDTH - 16.0, 38.0);
            let is_sel = selected.is_some_and(|s| s.id == t.id);
            if is_sel {
                p.fill_rounded_rect(rr, radius::BUTTON, pal.surface);
                p.stroke_rounded_rect(rr, radius::BUTTON, pal.accent.with_alpha(0.5), 1.0);
            }
            let status = if t.state == "active" {
                StepStatus::Active
            } else if t.landed() {
                StepStatus::Done
            } else {
                StepStatus::Failed
            };
            paint_step_glyph(p, pal, rr.x + 14.0, rr.y + 19.0, status, interaction.anim_time);
            p.draw_text(
                &t.title,
                FRect::new(rr.x + 26.0, rr.y + 4.0, rr.w - 76.0, 17.0),
                FontSpec::ui(
                    font::BODY,
                    if is_sel {
                        FontWeight::Semibold
                    } else {
                        FontWeight::Regular
                    },
                ),
                pal.ink,
                TextAlign::Leading,
                true,
                false,
            );
            p.draw_text(
                &format_clock_time(t.started_ms),
                FRect::new(rr.x + 26.0, rr.y + 20.0, 80.0, 14.0),
                FontSpec::ui(font::CAPTION, FontWeight::Regular),
                pal.ink_subtle,
                TextAlign::Leading,
                true,
                false,
            );
            p.draw_text(
                &format_duration(t.duration_secs(model.now_ms)),
                FRect::new(rr.x + rr.w - 50.0, rr.y + 4.0, 44.0, 30.0),
                FontSpec::mono(font::MONO_SIZE, FontWeight::Regular),
                pal.ink_muted,
                TextAlign::Trailing,
                true,
                false,
            );
            hits.push("hist_select", &t.id, rr);
            sy += 40.0;
        }
        sy += 6.0;
    }

    // Right detail area
    let dx = SIDEBAR_WIDTH + 24.0;
    let dw = (w - dx - 24.0).max(200.0);
    let Some(t) = selected else {
        let msg = if model.history_search.text.trim().is_empty() {
            "No tasks yet"
        } else {
            "No tasks match your search"
        };
        p.draw_text(
            msg,
            FRect::new(SIDEBAR_WIDTH, 0.0, w - SIDEBAR_WIDTH, h),
            FontSpec::ui(font::BODY, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Center,
            true,
            false,
        );
        return;
    };

    let mut dy = 22.0 - interaction.scroll_y;
    p.draw_text(
        &t.title,
        FRect::new(dx, dy, dw, 26.0),
        FontSpec::ui(font::TITLE, FontWeight::Semibold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    dy += 24.0;

    let waited_ms: f64 = t.steps.iter().filter_map(|s| s.waited_ms).sum();
    let mode_cap = {
        let mut c = t.mode.chars();
        match c.next() {
            Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
            None => "Background".to_string(),
        }
    };
    let mut meta = format!(
        "{} {} · {} · {} actions · {:.1} s",
        day_bucket(t.started_ms, model.now_ms),
        format_clock_time(t.started_ms),
        mode_cap,
        t.steps.len(),
        t.duration_secs(model.now_ms),
    );
    if waited_ms > 0.0 {
        meta.push_str(&format!(", {:.1} s of it waiting for you", waited_ms / 1000.0));
    }
    p.draw_text(
        &meta,
        FRect::new(dx, dy, dw, 18.0),
        FontSpec::ui(font::CAPTION, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    dy += 24.0;

    if !t.notes.is_empty() {
        let notes_joined = t.notes.join(" ");
        let card = FRect::new(dx, dy, dw, 42.0);
        paint_card(p, pal, card, radius::CARD, true, None);
        p.draw_text(
            &notes_joined,
            card.inset(12.0, 8.0),
            FontSpec::ui(font::BODY, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            true,
        );
        dy += 52.0;
    }

    // 6-clock legend + Waited hatch swatch
    let cols = clock_colors(pal);
    let mut lx = dx;
    for (i, name) in CLOCK_NAMES.iter().enumerate() {
        p.fill_rounded_rect(FRect::new(lx, dy + 4.0, 8.0, 8.0), 2.0, cols[i]);
        p.draw_text(
            name,
            FRect::new(lx + 12.0, dy, 38.0, 16.0),
            FontSpec::ui(font::CAPTION, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );
        lx += 48.0;
    }
    paint_hatch_rect(p, pal, FRect::new(lx, dy + 4.0, 8.0, 8.0));
    p.draw_text(
        "Waited for you",
        FRect::new(lx + 12.0, dy, 90.0, 16.0),
        FontSpec::ui(font::CAPTION, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    dy += 24.0;

    // Steps with 6-clock horizontal bars
    let max_step_ms = t.steps.iter().map(|s| s.total_ms()).fold(1.0_f64, f64::max);
    let bar_max_w = (dw - 260.0).clamp(110.0, 210.0);

    for (idx, step) in t.steps.iter().enumerate() {
        let row_h = if step.waited_ms.is_some_and(|w| w > 0.0) {
            52.0
        } else {
            42.0
        };
        p.draw_text(
            &format!("{}", idx + 1),
            FRect::new(dx, dy + 6.0, 18.0, 18.0),
            FontSpec::mono(font::MONO_SIZE, FontWeight::Regular),
            pal.ink_subtle,
            TextAlign::Leading,
            true,
            false,
        );
        p.draw_text(
            &step.line,
            FRect::new(dx + 20.0, dy + 4.0, 148.0, 16.0),
            FontSpec::mono(font::MONO_SIZE, FontWeight::Regular),
            pal.ink,
            TextAlign::Leading,
            true,
            false,
        );
        p.draw_text(
            &step.text,
            FRect::new(dx + 20.0, dy + 20.0, 148.0, 15.0),
            FontSpec::ui(font::CAPTION, FontWeight::Regular),
            pal.ink_subtle,
            TextAlign::Leading,
            true,
            false,
        );
        p.draw_icon(
            if step.ok { IconKind::Check } else { IconKind::Close },
            FRect::new(dx + 174.0, dy + 13.0, 10.0, 10.0),
            if step.ok { pal.live } else { pal.danger },
        );

        let vals = step.clock_values();
        let mut bx = dx + 194.0;
        let by = dy + 13.0;
        for (ci, &v) in vals.iter().enumerate() {
            if v <= 0.0 {
                continue;
            }
            let sw = ((v / max_step_ms) as f32 * bar_max_w).max(2.0);
            if ci == 3
                && let Some(waited) = step.waited_ms
                && waited > 0.0
            {
                let ww = ((waited / max_step_ms) as f32 * bar_max_w).min(sw);
                let act_w = (sw - ww).max(1.0);
                p.fill_rounded_rect(FRect::new(bx, by, act_w, 10.0), 2.0, cols[3]);
                paint_hatch_rect(p, pal, FRect::new(bx + act_w, by, ww.max(2.0), 10.0));
            } else {
                p.fill_rounded_rect(FRect::new(bx, by, sw, 10.0), 2.0, cols[ci]);
            }
            bx += sw + 1.5;
        }
        if let Some(waited) = step.waited_ms
            && waited > 0.0
        {
            p.draw_text(
                &format!("waited {:.1} s for you", waited / 1000.0),
                FRect::new(dx + 194.0, by + 13.0, bar_max_w + 40.0, 14.0),
                FontSpec::ui(9.5, FontWeight::Regular),
                pal.warn_deep,
                TextAlign::Leading,
                true,
                false,
            );
        }

        p.draw_text(
            &format!("{:.2} s", step.total_ms() / 1000.0),
            FRect::new(dx + dw - 58.0, dy + 8.0, 58.0, 20.0),
            FontSpec::mono(font::MONO_SIZE, FontWeight::Semibold),
            pal.ink,
            TextAlign::Trailing,
            true,
            false,
        );

        dy += row_h;
        if idx + 1 < t.steps.len() {
            paint_divider(p, pal, dx, dy, dw);
        }
    }

    dy += 14.0;
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(dx, dy, 134.0, 28.0),
        "Replay in Dry-run",
        Some(IconKind::Play),
        "hist_replay",
        &t.id,
        false,
        interaction.hover_id.as_deref() == Some(&format!("hist_replay:{}", t.id)),
    );
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(dx + 144.0, dy, 96.0, 28.0),
        if model.history_copied { "Copied" } else { "Copy log" },
        Some(IconKind::Copy),
        "hist_copy_tsv",
        &t.id,
        false,
        interaction.hover_id.as_deref() == Some(&format!("hist_copy_tsv:{}", t.id)),
    );
    dy += 44.0;
    interaction.content_h = dy + interaction.scroll_y;
    paint_scrollbar(
        p,
        pal,
        w - 8.0,
        12.0,
        h - 24.0,
        interaction.scroll_y,
        interaction.content_h,
    );
}

fn selected_task<'a>(filtered: &'a [&'a TaskRecord], sel: Option<&str>) -> Option<&'a TaskRecord> {
    if let Some(id) = sel
        && let Some(found) = filtered.iter().copied().find(|t| t.id == id)
    {
        return Some(found);
    }
    filtered
        .iter()
        .copied()
        .find(|t| t.state != "active")
        .or_else(|| filtered.first().copied())
}

pub fn handle_history_event(model: &mut AppModel, ev: &ViewEvent) -> bool {
    match ev {
        ViewEvent::Click { id, arg, .. } => {
            model.active_field = if *id == "field_hist_search" {
                ActiveField::HistorySearch
            } else {
                ActiveField::None
            };
            model.history_search.focused = model.active_field == ActiveField::HistorySearch;
            match *id {
                "field_hist_search" => {}
                "hist_select" => {
                    model.history_selection = Some(arg.clone());
                    model.history_copied = false;
                }
                "hist_replay" => model.push_cmd(UiCommand::ReplayHistoryTask(arg.clone())),
                "hist_copy_tsv" => {
                    model.history_copied = true;
                    model.push_cmd(UiCommand::CopyHistoryTsv(arg.clone()));
                }
                _ => return false,
            }
            true
        }
        ViewEvent::KeyDown { vk, ctrl, .. } => {
            if model.active_field == ActiveField::HistorySearch {
                return handle_text_key(&mut model.history_search, *vk, *ctrl);
            }
            false
        }
        ViewEvent::Char { ch } => {
            if model.active_field == ActiveField::HistorySearch {
                return handle_text_char(&mut model.history_search, *ch);
            }
            false
        }
        ViewEvent::Closed => {
            model.history_open = false;
            true
        }
        ViewEvent::LostFocus => false,
    }
}

pub fn render_history_surface(
    engine: &D2DEngine,
    model: &AppModel,
    pal: &Palette,
    scale: f32,
) -> Result<RenderSurface, String> {
    let mut hits = HitMap::default();
    let mut inter = InteractionState::default();
    render_offscreen(engine, HISTORY_WIDTH, HISTORY_HEIGHT, scale, |p| {
        paint_history(p, pal, &mut hits, model, HISTORY_WIDTH, HISTORY_HEIGHT, &mut inter);
    })
}
