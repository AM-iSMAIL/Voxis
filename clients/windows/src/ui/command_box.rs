//! Voxis Desktop App main window (`820 x 640` default, scaling cleanly
//! from `420dp` compact width up to fullscreen / maximized).

use voxis_client_core::protocol::Mode;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE;

use super::controls::{
    InteractionState, ViewEvent, handle_text_char, handle_text_key, paint_card, paint_divider, paint_keycap,
    paint_link_button, paint_primary_button, paint_scrollbar, paint_secondary_button, paint_section_header,
    paint_segmented, paint_step_glyph, paint_switch, render_offscreen,
};
use super::draw::Point2;
use super::model::{ActiveField, AppModel, ConnectionStatus, SettingsTab, UiCommand, format_ago, format_elapsed};
use super::render::{D2DEngine, FRect, FontSpec, FontWeight, HitMap, IconKind, Painter, RenderSurface, TextAlign};
use super::store::{CompanionSettings, StepStatus, format_duration, provider_by_name};
use super::theme::{Palette, Rgba, ThemeMode, VOXIS_BORDER_BLUE, VOXIS_BORDER_CYAN, VOXIS_BORDER_VIOLET, font, radius};

pub const COMMAND_BOX_WIDTH: f32 = 820.0;
pub const COMMAND_BOX_HEIGHT: f32 = 640.0;

const PROMPT_CHIPS: [&str; 3] = ["Open Notepad", "Open Edge", "Describe this screen"];

pub fn measure_command_box_height(_model: &AppModel) -> f32 {
    COMMAND_BOX_HEIGHT
}

pub fn paint_command_box(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    w: f32,
    h: f32,
    interaction: &mut InteractionState,
) {
    p.fill_rect(FRect::new(0.0, 0.0, w, h), pal.canvas);

    let compact = w < 680.0;
    let header_h = if compact { 92.0 } else { 56.0 };
    let composer_h = 104.0;
    let body_top = header_h;
    let body_bottom = (h - composer_h).max(body_top + 60.0);
    let body_view_h = (body_bottom - body_top).max(40.0);

    // Responsive centered content column: min(w - 48, 920) on normal/fullscreen,
    // comfortably padded down to 420dp.
    let cw = if w >= 540.0 {
        (w - 48.0).min(920.0)
    } else {
        (w - 32.0).max(280.0)
    };
    let cx = (w - cw) * 0.5;

    // 1. Measure scrollable body first so we can clamp scroll_y cleanly.
    let body_content_h = measure_body_height(p, model, cx, cw, body_view_h);
    let max_scroll = (body_content_h - body_view_h).max(0.0);
    interaction.scroll_y = interaction.scroll_y.clamp(0.0, max_scroll);
    interaction.content_h = header_h + body_content_h + composer_h;

    // 2. Paint scrollable workspace body clipped strictly to [body_top, body_bottom].
    let mut body_hits = HitMap::default();
    let clip_rect = D2D_RECT_F {
        left: 0.0,
        top: body_top,
        right: w,
        bottom: body_bottom,
    };
    unsafe {
        p.rt.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }
    paint_workspace_body(
        p,
        pal,
        &mut body_hits,
        model,
        cx,
        cw,
        body_top,
        body_view_h,
        body_content_h,
        interaction,
    );
    unsafe {
        p.rt.PopAxisAlignedClip();
    }

    let body_clip = FRect::new(0.0, body_top, w, body_view_h);
    push_clipped_hits(hits, body_hits, body_clip);

    if body_content_h > body_view_h + 1.0 {
        paint_scrollbar(
            p,
            pal,
            w - 7.0,
            body_top + 6.0,
            (body_view_h - 12.0).max(20.0),
            interaction.scroll_y,
            body_content_h,
        );
    }

    // 3. Paint opaque fixed header & bottom composer bar on top.
    paint_header(p, pal, hits, model, w, header_h, compact, interaction);
    paint_composer_bar(p, pal, hits, model, w, h, cx, cw, composer_h, interaction);
}

fn push_clipped_hits(dst: &mut HitMap, src: HitMap, clip: FRect) {
    for r in src.regions {
        let x0 = r.rect.x.max(clip.x);
        let y0 = r.rect.y.max(clip.y);
        let x1 = (r.rect.x + r.rect.w).min(clip.x + clip.w);
        let y1 = (r.rect.y + r.rect.h).min(clip.y + clip.h);
        if x1 - x0 > 1.0 && y1 - y0 > 1.0 {
            dst.push(r.id, r.arg, FRect::new(x0, y0, x1 - x0, y1 - y0));
        }
    }
}

// ============================================================================
// Zone 1: Brand Header
// ============================================================================

fn paint_header(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    w: f32,
    header_h: f32,
    compact: bool,
    interaction: &InteractionState,
) {
    let dark = pal.mode == ThemeMode::Dark;
    p.fill_rect(
        FRect::new(0.0, 0.0, w, header_h),
        if dark { Rgba::hex(0x06080C) } else { pal.surface },
    );
    if dark {
        p.draw_line(0.0, header_h, w, header_h, Rgba::hex_alpha(0xFFFFFF, 0.10), 1.0, false);
    } else {
        paint_divider(p, pal, 0.0, header_h, w);
    }

    let pad_x = if w < 540.0 { 12.0 } else { 20.0 };
    let row1_h = if compact { 48.0 } else { 56.0 };

    // Left: Voxis mark + wordmark + status pill
    let (_, status_buddy) = model.status_badge();
    let logo_size = 24.0;
    let logo_y = (row1_h - logo_size) * 0.5;
    p.draw_drop_mark(pad_x, logo_y, logo_size, status_buddy, pal, 0.9);

    let title_x = pad_x + logo_size + 8.0;
    let title_spec = FontSpec::ui(font::TITLE, FontWeight::Semibold);
    let (title_tw, _) = p.engine.measure_text("Voxis", title_spec, 140.0, false);
    let title_w = title_tw.ceil().max(48.0);
    p.draw_text(
        "Voxis",
        FRect::new(title_x, 0.0, title_w + 4.0, row1_h),
        title_spec,
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );

    let (pill_label, pill_dot, pill_bg) = match &model.status {
        ConnectionStatus::Connected => {
            if model.voice_speaking {
                ("Speaking", pal.sky, pal.accent_soft)
            } else if model.listening {
                ("Listening", pal.sky, pal.accent_soft)
            } else if model.live {
                ("Live", pal.sky, pal.accent_soft)
            } else if model.current.is_some() {
                let (lbl, bs) = model.status_badge();
                (lbl, bs.dot_color(pal), pal.surface_raised)
            } else {
                (
                    "Connected",
                    pal.live,
                    if dark {
                        Rgba::hex(0x091117)
                    } else {
                        pal.live.with_alpha(0.12)
                    },
                )
            }
        }
        ConnectionStatus::Connecting => ("Starting", pal.accent_hi, pal.accent_soft),
        ConnectionStatus::Unreachable(_) | ConnectionStatus::Off => ("Offline", pal.ink_subtle, pal.surface_raised),
    };
    let pill_dot_col = if matches!(model.status, ConnectionStatus::Unreachable(_)) {
        pal.danger
    } else {
        pill_dot
    };
    let pill_bg_col = if matches!(model.status, ConnectionStatus::Unreachable(_)) {
        pal.danger.with_alpha(0.12)
    } else {
        pill_bg
    };

    let audio_live = model.listening || model.live || model.voice_speaking;
    let pill_spec = FontSpec::ui(font::CAPTION, FontWeight::Medium);
    let (pill_tw, _) = p.engine.measure_text(pill_label, pill_spec, 120.0, false);
    let lead_w = if audio_live { 20.0 } else { 17.0 };
    let pill_w = (pill_tw + lead_w + 11.0).ceil();
    let pill_h = 24.0;
    let pill_x = title_x + title_w + 12.0;
    let pill_y = (row1_h - pill_h) * 0.5;
    let pill_rect = FRect::new(pill_x, pill_y, pill_w, pill_h);
    p.fill_rounded_rect(pill_rect, pill_h * 0.5, pill_bg_col);
    p.stroke_rounded_rect(
        pill_rect,
        pill_h * 0.5,
        if pal.high_contrast {
            pal.hairline_strong
        } else if dark {
            Rgba::hex_alpha(0xFFFFFF, 0.18)
        } else {
            pill_dot_col.with_alpha(0.32)
        },
        0.8,
    );
    if audio_live {
        paint_mini_bars(
            p,
            pill_x + 8.0,
            pill_y + pill_h * 0.5,
            model.mic_level as f32,
            model.voice_speaking,
            interaction.anim_time,
            pill_dot_col,
        );
    } else {
        p.fill_circle(pill_x + 10.0, pill_y + pill_h * 0.5, 3.2, pill_dot_col);
    }
    p.draw_text(
        pill_label,
        FRect::new(pill_x + lead_w, pill_y, pill_tw + 4.0, pill_h),
        pill_spec,
        if matches!(model.status, ConnectionStatus::Connected) && !audio_live && model.current.is_none() {
            pal.ok_text
        } else if matches!(model.status, ConnectionStatus::Unreachable(_)) {
            pal.danger
        } else {
            pal.ink_muted
        },
        TextAlign::Leading,
        true,
        false,
    );
    let left_end = pill_x + pill_w;

    // Far Right: History, Settings, Quit (native title bar already provides min/max/close)
    let btn_h = 32.0;
    let btn_y = (row1_h - btn_h) * 0.5;
    let gap = 8.0;
    let mut rx = w - pad_x;

    // Quit button
    let quit_w = if compact { 44.0 } else { 48.0 };
    rx -= quit_w;
    let quit_rect = FRect::new(rx, btn_y, quit_w, btn_h);
    let quit_hov = interaction.hover_id.as_deref() == Some("cb_quit:");
    if quit_hov {
        p.fill_rounded_rect(quit_rect, radius::BUTTON, pal.danger.with_alpha(0.12));
    }
    p.draw_text(
        "Quit",
        quit_rect,
        FontSpec::ui(font::LABEL, FontWeight::Medium),
        if quit_hov { pal.danger } else { pal.ink_muted },
        TextAlign::Center,
        true,
        false,
    );
    hits.push("cb_quit", "", quit_rect);

    // Settings button
    let set_w = if compact { 32.0 } else { 84.0 };
    rx -= gap + set_w;
    let set_rect = FRect::new(rx, btn_y, set_w, btn_h);
    let set_hov = interaction.hover_id.as_deref() == Some("cb_open_settings:");
    paint_header_action(
        p,
        pal,
        set_rect,
        if compact { None } else { Some("Settings") },
        Some(IconKind::Gear),
        set_hov,
    );
    hits.push("cb_open_settings", "", set_rect);

    // History button
    let hist_w = if compact { 56.0 } else { 60.0 };
    rx -= gap + hist_w;
    let hist_rect = FRect::new(rx, btn_y, hist_w, btn_h);
    let hist_hov = interaction.hover_id.as_deref() == Some("cb_open_history:");
    paint_header_action(p, pal, hist_rect, Some("History"), None, hist_hov);
    hits.push("cb_open_history", "", hist_rect);
    let right_start = rx;

    // Mode selector (keep exact args: dry-run, background, drive, guide)
    let mode_opts = [
        ("dry-run", "Preview", true),
        ("background", "App", true),
        ("drive", "Control", true),
        ("guide", "Guide", true),
    ];
    let mode_rect = if compact {
        FRect::new(pad_x, 52.0, (w - pad_x * 2.0).max(200.0), 32.0)
    } else {
        let mode_w = 280.0_f32.min((right_start - left_end - 24.0).max(208.0));
        let min_x = left_end + 12.0;
        let max_x = (right_start - 12.0 - mode_w).max(min_x);
        let mode_x = ((w - mode_w) * 0.5).clamp(min_x, max_x);
        FRect::new(mode_x, (row1_h - 32.0) * 0.5, mode_w, 32.0)
    };
    paint_segmented(
        p,
        pal,
        hits,
        mode_rect,
        &mode_opts,
        model.settings.mode.as_str(),
        "cb_mode",
    );
}

fn paint_header_action(
    p: &Painter<'_>,
    pal: &Palette,
    rect: FRect,
    label: Option<&str>,
    icon: Option<IconKind>,
    hovered: bool,
) {
    if hovered {
        p.fill_rounded_rect(rect, radius::BUTTON, pal.surface_raised);
        p.stroke_rounded_rect(rect, radius::BUTTON, pal.hairline_strong, 0.75);
    }
    let fg = if hovered { pal.ink } else { pal.ink_muted };
    match (icon, label) {
        (Some(ic), Some(lbl)) => {
            p.draw_icon(
                ic,
                FRect::new(rect.x + 8.0, rect.y + (rect.h - 14.0) * 0.5, 14.0, 14.0),
                fg,
            );
            p.draw_text(
                lbl,
                FRect::new(rect.x + 28.0, rect.y, rect.w - 36.0, rect.h),
                FontSpec::ui(font::LABEL, FontWeight::Medium),
                fg,
                TextAlign::Leading,
                true,
                false,
            );
        }
        (Some(ic), None) => {
            p.draw_icon(
                ic,
                FRect::new(
                    rect.x + (rect.w - 14.0) * 0.5,
                    rect.y + (rect.h - 14.0) * 0.5,
                    14.0,
                    14.0,
                ),
                fg,
            );
        }
        (None, Some(lbl)) => {
            p.draw_text(
                lbl,
                rect,
                FontSpec::ui(font::LABEL, FontWeight::Medium),
                fg,
                TextAlign::Center,
                true,
                false,
            );
        }
        (None, None) => {}
    }
}

// ============================================================================
// Zone 2 & 3: Workspace Body (Measured Banners + Idle Hero / Answer / Now / Recent)
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct BannerMetrics {
    brain_h: f32,
    brain_inline_btn: bool,
    offer_h: f32,
    offer_inline_link: bool,
    drive_h: f32,
    bg_app_h: f32,
    talk_note_h: f32,
    update_h: f32,
}

fn measure_banners(p: &Painter<'_>, model: &AppModel, cw: f32) -> BannerMetrics {
    let mut m = BannerMetrics {
        brain_h: 0.0,
        brain_inline_btn: false,
        offer_h: 0.0,
        offer_inline_link: false,
        drive_h: 0.0,
        bg_app_h: 0.0,
        talk_note_h: 0.0,
        update_h: 0.0,
    };
    let body_spec = FontSpec::ui(font::BODY, FontWeight::Regular);
    let cap_spec = FontSpec::ui(font::CAPTION, FontWeight::Regular);

    if let Some(note) = &model.brain_note
        && model.status != ConnectionStatus::Connected
    {
        let failed = matches!(model.status, ConnectionStatus::Unreachable(_));
        let full_w = (cw - 46.0).max(80.0);
        let (tw, th) = p.engine.measure_text(note, body_spec, full_w, true);
        if failed && th <= 22.0 && tw <= (cw - 132.0) {
            m.brain_inline_btn = true;
            m.brain_h = 44.0;
        } else if failed {
            m.brain_h = 12.0 + th.max(18.0) + 10.0 + 28.0 + 12.0;
        } else {
            m.brain_h = (12.0 + th.max(18.0) + 12.0).max(40.0);
        }
    }

    if let Some(offer) = model.model_offer() {
        let text_w = (cw - 46.0).max(80.0);
        let (_, th) = p.engine.measure_text(&offer.note, body_spec, text_w, true);
        let btn_w = (offer.title.chars().count() as f32 * 6.8 + 26.0).clamp(116.0, cw - 28.0);
        let inline_link = offer.provider.is_some() && (14.0 + btn_w + 12.0 + 96.0 <= cw - 14.0);
        m.offer_inline_link = inline_link;
        let btn_rows_h = if offer.provider.is_some() && !inline_link {
            28.0 + 8.0 + 20.0
        } else {
            28.0
        };
        m.offer_h = 12.0 + th.max(18.0) + 12.0 + btn_rows_h + 12.0;
    }

    if model.drive_consent_prompt {
        let msg = "Control mode moves your pointer and types on screen. Press Esc twice any time to stop.";
        let (_, th) = p.engine.measure_text(msg, body_spec, (cw - 28.0).max(80.0), true);
        m.drive_h = 12.0 + th.max(18.0) + 12.0 + 28.0 + 12.0;
    } else if model.effective_mode() == Mode::Background && model.shared_app().is_none() {
        let msg = "App mode needs one app selected — pick an app or switch to Control to click & type anywhere.";
        let (_, th) = p.engine.measure_text(msg, body_spec, (cw - 28.0).max(80.0), true);
        m.bg_app_h = 12.0 + th.max(18.0) + 12.0 + 28.0 + 12.0;
    }

    if let Some(note) = model.talk_moved_note.as_deref().or(model.shortcut_note.as_deref()) {
        let (_, th) = p.engine.measure_text(note, cap_spec, (cw - 114.0).max(80.0), true);
        m.talk_note_h = (10.0 + th.max(16.0) + 10.0).max(36.0);
    }

    if let Some(up_note) = &model.update.banner_note {
        let (_, th) = p.engine.measure_text(up_note, cap_spec, (cw - 154.0).max(80.0), true);
        m.update_h = (10.0 + th.max(16.0) + 10.0).max(36.0);
    }

    m
}

fn measure_answer_card_height(p: &Painter<'_>, model: &AppModel, cw: f32) -> f32 {
    let Some(ans) = &model.answer else {
        return 0.0;
    };
    let text_w = (cw - 32.0).max(80.0);
    let (_, ans_h) = p
        .engine
        .measure_text(ans, FontSpec::ui(font::BODY, FontWeight::Regular), text_w, true);
    let btn_rows = answer_button_rows_height(model, cw);
    14.0 + 22.0 + 8.0 + ans_h.max(20.0) + 14.0 + btn_rows + 14.0
}

fn answer_button_specs(model: &AppModel) -> Vec<(&'static str, IconKind, &'static str, f32)> {
    let mut btns = vec![("Copy", IconKind::Copy, "cb_copy_answer", 76.0)];
    if !model.answer_is_problem {
        btns.push(("Type into app", IconKind::Insert, "cb_insert_answer", 122.0));
    } else {
        btns.push(("Copy report", IconKind::Bug, "cb_copy_report", 114.0));
    }
    btns.push(("Speak", IconKind::Waveform, "cb_speak_answer", 82.0));
    btns
}

fn answer_button_rows_height(model: &AppModel, cw: f32) -> f32 {
    let avail = (cw - 32.0).max(120.0);
    let mut x = 0.0;
    let mut rows = 1usize;
    for &(_, _, _, bw) in &answer_button_specs(model) {
        if x > 0.0 && x + bw > avail {
            rows += 1;
            x = bw + 8.0;
        } else {
            x += bw + 8.0;
        }
    }
    if model.answer_note.is_some() && x + 84.0 > avail {
        rows += 1;
    }
    rows as f32 * 28.0 + (rows.saturating_sub(1) as f32) * 8.0
}

fn measure_chips_height(p: &Painter<'_>, cw: f32) -> f32 {
    let spec = FontSpec::ui(font::LABEL, FontWeight::Medium);
    let gap = 8.0;
    let mut row_w = 0.0;
    let mut rows = 1usize;
    for chip in PROMPT_CHIPS {
        let (tw, _) = p.engine.measure_text(chip, spec, (cw - 32.0).max(80.0), false);
        let chip_w = (((tw + 32.0) / 4.0).ceil() * 4.0).min(cw);
        if row_w > 0.0 && row_w + gap + chip_w > cw {
            rows += 1;
            row_w = chip_w;
        } else if row_w > 0.0 {
            row_w += gap + chip_w;
        } else {
            row_w = chip_w;
        }
    }
    rows as f32 * 32.0 + (rows.saturating_sub(1) as f32) * 8.0
}

fn measure_body_height(p: &Painter<'_>, model: &AppModel, _cx: f32, cw: f32, body_view_h: f32) -> f32 {
    let bm = measure_banners(p, model, cw);
    let mut h = 16.0; // top pad

    for bh in [
        bm.brain_h,
        bm.offer_h,
        bm.drive_h,
        bm.bg_app_h,
        bm.talk_note_h,
        bm.update_h,
    ] {
        if bh > 0.0 {
            h += bh + 12.0;
        }
    }

    let is_idle = model.current.is_none() && model.answer.is_none();
    if is_idle {
        let sending = idle_subtitle_text(model);
        let (_, sub_h) = p.engine.measure_text(
            &sending,
            FontSpec::ui(font::CALLOUT, FontWeight::Regular),
            (cw - 48.0).max(120.0),
            true,
        );
        let chips_h = measure_chips_height(p, cw);
        // Hero: logo(48) + wave(20) + title(32) + gap(4) + sub_h + gap(12) + mode_tag(28) + gap(20) + chips_h
        let hero_h = 48.0 + 20.0 + 32.0 + 4.0 + sub_h.max(20.0) + 12.0 + 28.0 + 20.0 + chips_h;
        let recent_preview_h = if model.recent_tasks().is_empty() {
            0.0
        } else {
            36.0 + model.recent_tasks().len() as f32 * 40.0
        };
        let spare = (body_view_h - (h + hero_h + recent_preview_h + 24.0)).max(0.0);
        h += ((spare * 0.42).min(64.0) / 4.0).floor() * 4.0 + hero_h + 24.0;
    } else {
        if model.answer.is_some() {
            h += measure_answer_card_height(p, model, cw) + 16.0;
        }
        if let Some(cur) = &model.current {
            h += 24.0; // section header
            let mut steps_h = 0.0;
            let step_text_w = (cw - 118.0).max(80.0);
            for s in cur.steps.iter().take(8) {
                let spec = FontSpec::ui(
                    if matches!(s.status, StepStatus::Active | StepStatus::Waiting) {
                        font::HEADLINE
                    } else {
                        font::BODY
                    },
                    FontWeight::Regular,
                );
                let (_, th) = p.engine.measure_text(&s.text, spec, step_text_w, true);
                steps_h += th.max(20.0) + 10.0;
            }
            h += 60.0 + steps_h + 12.0 + 16.0;
        }
    }

    let recent = model.recent_tasks();
    if !recent.is_empty() || !is_idle {
        let rows = recent.len().max(1);
        h += 36.0 + rows as f32 * 40.0 + 16.0;
    }

    h + 16.0
}

fn paint_workspace_body(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    cx: f32,
    cw: f32,
    body_top: f32,
    body_view_h: f32,
    _body_content_h: f32,
    interaction: &InteractionState,
) {
    let bm = measure_banners(p, model, cw);
    let mut y = body_top + 16.0 - interaction.scroll_y;

    // 1. Dynamic Banners (zero text-on-button overlap)
    if bm.brain_h > 0.0
        && let Some(note) = &model.brain_note
    {
        let failed = matches!(model.status, ConnectionStatus::Unreachable(_));
        let card = FRect::new(cx, y, cw, bm.brain_h);
        paint_card(
            p,
            pal,
            card,
            radius::CARD,
            false,
            Some(if failed {
                pal.danger.with_alpha(0.60)
            } else {
                pal.accent.with_alpha(0.55)
            }),
        );
        p.draw_icon(
            if failed { IconKind::Warning } else { IconKind::Refresh },
            FRect::new(card.x + 14.0, card.y + 13.0, 14.0, 14.0),
            if failed { pal.danger } else { pal.accent },
        );
        if bm.brain_inline_btn {
            p.draw_text(
                note,
                FRect::new(card.x + 36.0, card.y, cw - 124.0, card.h),
                FontSpec::ui(font::BODY, FontWeight::Regular),
                pal.ink,
                TextAlign::Leading,
                true,
                false,
            );
            let retry_r = FRect::new(card.x + card.w - 82.0, card.y + (card.h - 28.0) * 0.5, 68.0, 28.0);
            paint_secondary_button(
                p,
                pal,
                hits,
                retry_r,
                "Retry",
                Some(IconKind::Refresh),
                "cb_retry_connect",
                "",
                false,
                interaction.hover_id.as_deref() == Some("cb_retry_connect:"),
            );
        } else {
            let text_w = (cw - 46.0).max(80.0);
            let (_, th) = p
                .engine
                .measure_text(note, FontSpec::ui(font::BODY, FontWeight::Regular), text_w, true);
            p.draw_text(
                note,
                FRect::new(card.x + 36.0, card.y + 11.0, text_w, th.max(18.0) + 4.0),
                FontSpec::ui(font::BODY, FontWeight::Regular),
                pal.ink,
                TextAlign::Leading,
                false,
                true,
            );
            if failed {
                let retry_r = FRect::new(card.x + 36.0, card.y + 12.0 + th.max(18.0) + 10.0, 78.0, 28.0);
                paint_secondary_button(
                    p,
                    pal,
                    hits,
                    retry_r,
                    "Retry",
                    Some(IconKind::Refresh),
                    "cb_retry_connect",
                    "",
                    false,
                    interaction.hover_id.as_deref() == Some("cb_retry_connect:"),
                );
            }
        }
        y += bm.brain_h + 12.0;
    }

    if bm.offer_h > 0.0
        && let Some(offer) = model.model_offer()
    {
        let card = FRect::new(cx, y, cw, bm.offer_h);
        paint_card(p, pal, card, radius::CARD, false, Some(pal.accent.with_alpha(0.65)));
        p.draw_icon(
            IconKind::Warning,
            FRect::new(card.x + 14.0, card.y + 13.0, 14.0, 14.0),
            pal.accent,
        );
        let text_w = (cw - 46.0).max(80.0);
        let (_, th) = p
            .engine
            .measure_text(&offer.note, FontSpec::ui(font::BODY, FontWeight::Regular), text_w, true);
        p.draw_text(
            &offer.note,
            FRect::new(card.x + 36.0, card.y + 11.0, text_w, th.max(18.0) + 4.0),
            FontSpec::ui(font::BODY, FontWeight::Regular),
            pal.ink,
            TextAlign::Leading,
            false,
            true,
        );
        let btn_y = card.y + 12.0 + th.max(18.0) + 12.0;
        let btn_w = (offer.title.chars().count() as f32 * 6.8 + 26.0).clamp(116.0, cw - 28.0);
        paint_primary_button(
            p,
            pal,
            hits,
            FRect::new(card.x + 14.0, btn_y, btn_w, 28.0),
            &offer.title,
            "cb_accept_offer",
            "",
            false,
            interaction.hover_id.as_deref() == Some("cb_accept_offer:"),
        );
        if offer.provider.is_some() {
            let link_rect = if bm.offer_inline_link {
                FRect::new(card.x + 26.0 + btn_w, btn_y + 4.0, 92.0, 20.0)
            } else {
                FRect::new(card.x + 14.0, btn_y + 36.0, 92.0, 20.0)
            };
            paint_link_button(p, pal, hits, link_rect, "Other models", "cb_open_models", "", false);
        }
        y += bm.offer_h + 12.0;
    }

    if bm.drive_h > 0.0 {
        let msg = "Control mode moves your pointer and types on screen. Press Esc twice any time to stop.";
        let card = FRect::new(cx, y, cw, bm.drive_h);
        paint_card(p, pal, card, radius::CARD, false, Some(pal.accent.with_alpha(0.75)));
        let text_w = (cw - 28.0).max(80.0);
        let (_, th) = p
            .engine
            .measure_text(msg, FontSpec::ui(font::BODY, FontWeight::Regular), text_w, true);
        p.draw_text(
            msg,
            FRect::new(card.x + 14.0, card.y + 11.0, text_w, th.max(18.0) + 4.0),
            FontSpec::ui(font::BODY, FontWeight::Regular),
            pal.ink,
            TextAlign::Leading,
            false,
            true,
        );
        let btn_y = card.y + 12.0 + th.max(18.0) + 12.0;
        paint_primary_button(
            p,
            pal,
            hits,
            FRect::new(card.x + 14.0, btn_y, 138.0, 28.0),
            "Allow Control mode",
            "cb_enable_drive",
            "",
            false,
            interaction.hover_id.as_deref() == Some("cb_enable_drive:"),
        );
        paint_link_button(
            p,
            pal,
            hits,
            FRect::new(card.x + 162.0, btn_y + 4.0, 56.0, 20.0),
            "Cancel",
            "cb_cancel_drive",
            "",
            false,
        );
        y += bm.drive_h + 12.0;
    } else if bm.bg_app_h > 0.0 {
        let msg = "App mode needs one app selected — pick an app or switch to Control to click & type anywhere.";
        let card = FRect::new(cx, y, cw, bm.bg_app_h);
        paint_card(p, pal, card, radius::CARD, false, Some(pal.accent.with_alpha(0.65)));
        let text_w = (cw - 28.0).max(80.0);
        let (_, th) = p
            .engine
            .measure_text(msg, FontSpec::ui(font::BODY, FontWeight::Regular), text_w, true);
        p.draw_text(
            msg,
            FRect::new(card.x + 14.0, card.y + 11.0, text_w, th.max(18.0) + 4.0),
            FontSpec::ui(font::BODY, FontWeight::Regular),
            pal.ink,
            TextAlign::Leading,
            false,
            true,
        );
        let btn_y = card.y + 12.0 + th.max(18.0) + 12.0;
        paint_primary_button(
            p,
            pal,
            hits,
            FRect::new(card.x + 14.0, btn_y, 132.0, 28.0),
            "Switch to Control",
            "cb_switch_to_drive",
            "",
            false,
            interaction.hover_id.as_deref() == Some("cb_switch_to_drive:"),
        );
        paint_link_button(
            p,
            pal,
            hits,
            FRect::new(card.x + 156.0, btn_y + 4.0, 88.0, 20.0),
            "Pick an app",
            "cb_open_privacy",
            "",
            false,
        );
        y += bm.bg_app_h + 12.0;
    }

    if bm.talk_note_h > 0.0
        && let Some(note) = model.talk_moved_note.as_deref().or(model.shortcut_note.as_deref())
    {
        let card = FRect::new(cx, y, cw, bm.talk_note_h);
        paint_card(p, pal, card, radius::CARD, true, Some(pal.accent.with_alpha(0.55)));
        p.draw_icon(
            IconKind::Keyboard,
            FRect::new(card.x + 14.0, card.y + (card.h - 12.0) * 0.5, 12.0, 12.0),
            pal.accent,
        );
        p.draw_text(
            note,
            FRect::new(card.x + 34.0, card.y + 6.0, (cw - 114.0).max(80.0), card.h - 12.0),
            FontSpec::ui(font::CAPTION, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            true,
        );
        paint_link_button(
            p,
            pal,
            hits,
            FRect::new(card.x + card.w - 68.0, card.y + (card.h - 20.0) * 0.5, 56.0, 20.0),
            if model.talk_moved_note.is_some() {
                "OK"
            } else {
                "Change"
            },
            if model.talk_moved_note.is_some() {
                "cb_dismiss_talk_note"
            } else {
                "cb_open_shortcuts"
            },
            "",
            true,
        );
        y += bm.talk_note_h + 12.0;
    }

    if bm.update_h > 0.0
        && let Some(up_note) = &model.update.banner_note
    {
        let card = FRect::new(cx, y, cw, bm.update_h);
        paint_card(p, pal, card, radius::CARD, true, Some(pal.sky.with_alpha(0.55)));
        p.draw_icon(
            IconKind::Info,
            FRect::new(card.x + 14.0, card.y + (card.h - 12.0) * 0.5, 12.0, 12.0),
            pal.sky,
        );
        p.draw_text(
            up_note,
            FRect::new(card.x + 34.0, card.y + 6.0, (cw - 154.0).max(80.0), card.h - 12.0),
            FontSpec::ui(font::CAPTION, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            true,
        );
        paint_link_button(
            p,
            pal,
            hits,
            FRect::new(card.x + card.w - 114.0, card.y + (card.h - 20.0) * 0.5, 62.0, 20.0),
            "Download",
            "cb_open_update",
            "",
            true,
        );
        paint_link_button(
            p,
            pal,
            hits,
            FRect::new(card.x + card.w - 48.0, card.y + (card.h - 20.0) * 0.5, 38.0, 20.0),
            "Later",
            "cb_dismiss_update",
            "",
            false,
        );
        y += bm.update_h + 12.0;
    }

    // 2. Idle Welcome Hero OR Active Answer & Task Workspace
    let is_idle = model.current.is_none() && model.answer.is_none();
    if is_idle {
        let subtitle = idle_subtitle_text(model);
        let sub_w = (cw - 48.0).max(120.0);
        let (_, sub_h) =
            p.engine
                .measure_text(&subtitle, FontSpec::ui(font::CALLOUT, FontWeight::Regular), sub_w, true);
        let chips_h = measure_chips_height(p, cw);
        let hero_h = 48.0 + 20.0 + 32.0 + 4.0 + sub_h.max(20.0) + 12.0 + 28.0 + 20.0 + chips_h;
        let recent_preview_h = if model.recent_tasks().is_empty() {
            0.0
        } else {
            36.0 + model.recent_tasks().len() as f32 * 40.0
        };
        let used_above = y - (body_top + 16.0 - interaction.scroll_y);
        let spare = (body_view_h - (used_above + hero_h + recent_preview_h + 40.0)).max(0.0);
        y += ((spare * 0.42).min(64.0) / 4.0).floor() * 4.0;

        let dark = pal.mode == ThemeMode::Dark;
        let logo_sz = 48.0;
        let logo_x = cx + (cw - logo_sz) * 0.5;
        let logo_cx = cx + cw * 0.5;
        let logo_cy = y + logo_sz * 0.5;
        if dark {
            // Soft dual cyan-left / violet-right ambient aura behind the Voxis mark.
            p.fill_radial_glow(
                logo_cx - 26.0,
                logo_cy - 6.0,
                156.0,
                104.0,
                Rgba::hex_alpha(0x06B6D4, 0.31),
                Rgba::hex_alpha(0x0891B2, 0.11),
            );
            p.fill_radial_glow(
                logo_cx + 28.0,
                logo_cy - 2.0,
                160.0,
                104.0,
                Rgba::hex_alpha(0x9333EA, 0.33),
                Rgba::hex_alpha(0x6D28D9, 0.11),
            );
        }

        // Centered Voxis mark
        let (_, hero_buddy) = model.status_badge();
        p.draw_drop_mark(logo_x, y, logo_sz, hero_buddy, pal, 0.95);
        y += logo_sz;

        // Real-time mini cyan->blue->violet horizon visualizer right under the mark
        paint_hero_wave(p, pal, model, logo_cx, y + 10.0, cw.min(280.0), interaction.anim_time);
        y += 20.0;

        p.draw_text(
            "Voice and screen control",
            FRect::new(cx, y, cw, 32.0),
            FontSpec::ui(font::DISPLAY, FontWeight::Medium),
            pal.ink,
            TextAlign::Center,
            true,
            false,
        );
        y += 36.0;

        p.draw_text(
            &subtitle,
            FRect::new(cx + (cw - sub_w) * 0.5, y, sub_w, sub_h.max(20.0) + 4.0),
            FontSpec::ui(font::CALLOUT, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Center,
            false,
            true,
        );
        y += sub_h.max(20.0) + 12.0;

        // Mode status tag with cyan-to-violet gradient border
        let mode_summary = mode_pill_text(model);
        let mode_spec = FontSpec::ui(font::CAPTION, FontWeight::Medium);
        let (mtw, _) = p
            .engine
            .measure_text(mode_summary, mode_spec, (cw - 32.0).max(120.0), false);
        let mp_w = (((mtw + 24.0) / 4.0).ceil() * 4.0).min(cw);
        let mp_r = FRect::new(cx + (cw - mp_w) * 0.5, y, mp_w, 28.0);
        if dark {
            let pill_stops = [
                (0.0, Rgba::hex_alpha(0x0891B2, 0.22)),
                (0.55, Rgba::hex_alpha(0x1E3A8A, 0.16)),
                (1.0, Rgba::hex_alpha(0x6D28D9, 0.22)),
            ];
            p.fill_gradient_rect_stops(mp_r, radius::BUTTON, &pill_stops, mp_r.x + mp_r.w, mp_r.y);
            p.stroke_voxis_border(mp_r, radius::BUTTON, pal, 1.05, 0.85, false);
        } else {
            p.fill_rounded_rect(mp_r, radius::BUTTON, pal.surface);
            p.stroke_rounded_rect(mp_r, radius::BUTTON, pal.hairline, 0.75);
        }
        p.draw_text(
            mode_summary,
            mp_r,
            mode_spec,
            if dark { Rgba::hex(0xD8E2F0) } else { pal.ink_muted },
            TextAlign::Center,
            true,
            false,
        );
        y += 48.0;

        // 3 Clickable Prompt Chips (flow-wrapped & centered)
        y = paint_prompt_chips(p, pal, hits, cx, y, cw, interaction);
        y += 24.0;
    } else {
        if let Some(ans) = &model.answer {
            let card_h = measure_answer_card_height(p, model, cw);
            let card = FRect::new(cx, y, cw, card_h);
            let border = if model.answer_is_problem {
                Some(pal.danger.with_alpha(0.65))
            } else {
                Some(pal.hairline_strong)
            };
            paint_card(p, pal, card, radius::CARD, false, border);

            let inner_x = card.x + 16.0;
            let inner_w = (card.w - 32.0).max(80.0);
            let mut cy = card.y + 14.0;

            p.draw_icon(
                if model.answer_is_problem {
                    IconKind::Warning
                } else {
                    IconKind::Chat
                },
                FRect::new(inner_x, cy + 3.0, 14.0, 14.0),
                if model.answer_is_problem {
                    pal.danger
                } else {
                    pal.accent
                },
            );
            p.draw_text(
                if model.answer_is_problem {
                    "What happened"
                } else {
                    "Answer"
                },
                FRect::new(inner_x + 22.0, cy, inner_w - 92.0, 20.0),
                FontSpec::ui(font::HEADLINE, FontWeight::Semibold),
                if model.answer_is_problem { pal.danger } else { pal.ink },
                TextAlign::Leading,
                true,
                false,
            );
            paint_link_button(
                p,
                pal,
                hits,
                FRect::new(card.x + card.w - 72.0, cy, 56.0, 20.0),
                "Dismiss",
                "cb_dismiss_answer",
                "",
                false,
            );
            cy += 30.0;

            let (_, ans_h) = p
                .engine
                .measure_text(ans, FontSpec::ui(font::BODY, FontWeight::Regular), inner_w, true);
            p.draw_text(
                ans,
                FRect::new(inner_x, cy, inner_w, ans_h.max(20.0) + 4.0),
                FontSpec::ui(font::BODY, FontWeight::Regular),
                pal.ink,
                TextAlign::Leading,
                false,
                true,
            );
            cy += ans_h.max(20.0) + 14.0;

            // Flow-wrapped action row
            let mut bx = inner_x;
            let mut by = cy;
            for (label, icon, hit_id, bw) in answer_button_specs(model) {
                if bx > inner_x && bx + bw > inner_x + inner_w {
                    bx = inner_x;
                    by += 36.0;
                }
                let hov = interaction.hover_id.as_deref() == Some(&format!("{hit_id}:"));
                paint_secondary_button(
                    p,
                    pal,
                    hits,
                    FRect::new(bx, by, bw, 28.0),
                    label,
                    Some(icon),
                    hit_id,
                    "",
                    false,
                    hov,
                );
                bx += bw + 8.0;
            }
            if let Some(note) = &model.answer_note {
                if bx + 84.0 > inner_x + inner_w {
                    by += 34.0;
                    p.draw_text(
                        note,
                        FRect::new(inner_x, by, inner_w, 22.0),
                        FontSpec::ui(font::CAPTION, FontWeight::Medium),
                        pal.ok_text,
                        TextAlign::Leading,
                        true,
                        false,
                    );
                } else {
                    p.draw_text(
                        note,
                        FRect::new(bx + 4.0, by, (inner_x + inner_w - bx - 4.0).max(40.0), 28.0),
                        FontSpec::ui(font::CAPTION, FontWeight::Medium),
                        pal.ok_text,
                        TextAlign::Trailing,
                        true,
                        false,
                    );
                }
            }
            y += card_h + 16.0;
        }

        if let Some(cur) = &model.current {
            y = paint_section_header(p, pal, hits, cx, y, cw, "Active Task", None) + 4.0;

            let visible_steps = cur.steps.len().min(8);
            let step_text_w = (cw - 118.0).max(80.0);
            let mut step_heights = Vec::with_capacity(visible_steps);
            let mut steps_total_h = 0.0;
            for s in cur.steps.iter().take(visible_steps) {
                let spec = FontSpec::ui(
                    if matches!(s.status, StepStatus::Active | StepStatus::Waiting) {
                        font::HEADLINE
                    } else {
                        font::BODY
                    },
                    FontWeight::Regular,
                );
                let (_, th) = p.engine.measure_text(&s.text, spec, step_text_w, true);
                let rh = th.max(20.0) + 10.0;
                step_heights.push(rh);
                steps_total_h += rh;
            }
            let card_h = 60.0 + steps_total_h + 12.0;
            let card = FRect::new(cx, y, cw, card_h);
            paint_card(p, pal, card, radius::CARD, false, Some(pal.accent.with_alpha(0.45)));

            // Title + elapsed + Stop
            p.draw_text(
                &cur.title,
                FRect::new(card.x + 16.0, card.y + 12.0, (card.w - 150.0).max(80.0), 22.0),
                FontSpec::ui(font::HEADLINE, FontWeight::Semibold),
                pal.ink,
                TextAlign::Leading,
                true,
                false,
            );
            p.draw_text(
                &format_elapsed(cur.duration_secs(model.now_ms)),
                FRect::new(card.x + card.w - 130.0, card.y + 12.0, 46.0, 22.0),
                FontSpec::mono(font::MONO_SIZE, FontWeight::Medium),
                pal.ink_muted,
                TextAlign::Trailing,
                true,
                false,
            );
            let stop_r = FRect::new(card.x + card.w - 76.0, card.y + 10.0, 60.0, 26.0);
            let stop_hov = interaction.hover_id.as_deref() == Some("cb_stop:");
            p.fill_rounded_rect(
                stop_r,
                13.0,
                if stop_hov {
                    pal.danger.with_alpha(0.12)
                } else {
                    pal.surface_raised
                },
            );
            p.stroke_rounded_rect(
                stop_r,
                13.0,
                if stop_hov { pal.danger } else { pal.hairline_strong },
                0.85,
            );
            p.fill_rounded_rect(FRect::new(stop_r.x + 10.0, stop_r.y + 9.5, 7.0, 7.0), 1.5, pal.danger);
            p.draw_text(
                "Stop",
                FRect::new(stop_r.x + 21.0, stop_r.y, 34.0, stop_r.h),
                FontSpec::ui(font::LABEL, FontWeight::Semibold),
                if stop_hov { pal.danger } else { pal.ink },
                TextAlign::Leading,
                true,
                false,
            );
            hits.push("cb_stop", "", stop_r);

            // Steady progress bar (no looping breathing animation)
            let total_steps = cur.steps.len().max(1) as f32;
            let done_steps = cur.steps.iter().filter(|s| s.status == StepStatus::Done).count() as f32;
            let active_bonus = if cur
                .steps
                .iter()
                .any(|s| matches!(s.status, StepStatus::Active | StepStatus::Waiting))
            {
                0.35
            } else {
                0.0
            };
            let frac = ((done_steps + active_bonus) / total_steps).clamp(0.06, 1.0);
            let bar_r = FRect::new(card.x + 16.0, card.y + 42.0, card.w - 32.0, 4.0);
            p.fill_rounded_rect(bar_r, 2.0, pal.surface_raised);
            p.fill_rounded_rect(FRect::new(bar_r.x, bar_r.y, bar_r.w * frac, bar_r.h), 2.0, pal.accent);

            // Step timeline
            let line_x = card.x + 23.0;
            let mut ry = card.y + 56.0;
            if visible_steps > 1 {
                let first_cy = ry + step_heights[0] * 0.5;
                let last_cy = ry + steps_total_h - step_heights[visible_steps - 1] * 0.5;
                p.draw_line(line_x, first_cy, line_x, last_cy, pal.hairline_strong, 1.2, false);
            }
            for (i, s) in cur.steps.iter().take(visible_steps).enumerate() {
                let rh = step_heights[i];
                let glyph_cy = ry + rh * 0.5;
                paint_step_glyph(p, pal, line_x, glyph_cy, s.status, interaction.anim_time);
                let is_active = matches!(s.status, StepStatus::Active | StepStatus::Waiting);
                p.draw_text(
                    &s.text,
                    FRect::new(card.x + 38.0, ry + 4.0, step_text_w, rh - 8.0),
                    FontSpec::ui(
                        if is_active { font::HEADLINE } else { font::BODY },
                        if is_active {
                            FontWeight::Semibold
                        } else {
                            FontWeight::Regular
                        },
                    ),
                    if s.status == StepStatus::Todo {
                        pal.ink_subtle
                    } else {
                        pal.ink
                    },
                    TextAlign::Leading,
                    true,
                    true,
                );
                if s.status == StepStatus::Waiting {
                    p.draw_text(
                        &format!("in {}s", model.countdown),
                        FRect::new(card.x + card.w - 72.0, ry, 56.0, rh),
                        FontSpec::mono(font::MONO_SIZE, FontWeight::Medium),
                        pal.accent,
                        TextAlign::Trailing,
                        true,
                        false,
                    );
                } else if s.total_ms() > 0.0 {
                    p.draw_text(
                        &format!("{:.1}s", s.total_ms() / 1000.0),
                        FRect::new(card.x + card.w - 72.0, ry, 56.0, rh),
                        FontSpec::mono(font::MONO_SIZE, FontWeight::Regular),
                        pal.ink_subtle,
                        TextAlign::Trailing,
                        true,
                        false,
                    );
                }
                ry += rh;
            }
            y += card_h + 16.0;
        }
    }

    // 3. Recent Tasks card (header integrated inside glassmorphic obsidian card)
    let recent = model.recent_tasks();
    if !recent.is_empty() || !is_idle {
        let dark = pal.mode == ThemeMode::Dark;
        let rcw = if is_idle && cw > 720.0 { 720.0 } else { cw };
        let rcx = cx + (cw - rcw) * 0.5;
        let hdr_h = 36.0;
        let row_h = 40.0;
        let rows = recent.len().max(1);
        let card_h = hdr_h + rows as f32 * row_h;
        let card = FRect::new(rcx, y, rcw, card_h);

        if dark {
            p.fill_rounded_rect(card, radius::CARD, Rgba::hex(0x06090F));
            p.draw_card_sheen(card, radius::CARD);
            p.stroke_voxis_border(card, radius::CARD, pal, 1.15, 0.85, true);
        } else {
            paint_card(p, pal, card, radius::CARD, false, None);
        }

        // Card header: "Recent" on left, "See all" on right
        p.draw_text(
            "Recent",
            FRect::new(rcx + 16.0, y, rcw - 104.0, hdr_h),
            FontSpec::ui(font::CAPTION, FontWeight::Medium),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );
        paint_link_button(
            p,
            pal,
            hits,
            FRect::new(rcx + rcw - 68.0, y + (hdr_h - 20.0) * 0.5, 52.0, 20.0),
            "See all",
            "cb_open_history",
            "",
            true,
        );
        let list_y = y + hdr_h;
        if dark {
            p.draw_line(
                rcx + 1.0,
                list_y,
                rcx + rcw - 1.0,
                list_y,
                Rgba::hex_alpha(0xFFFFFF, 0.09),
                1.0,
                false,
            );
        } else {
            paint_divider(p, pal, rcx + 16.0, list_y, rcw - 32.0);
        }

        if recent.is_empty() {
            p.draw_text(
                "No recent tasks yet",
                FRect::new(rcx + 16.0, list_y, rcw - 32.0, row_h),
                FontSpec::ui(font::CALLOUT, FontWeight::Regular),
                pal.ink_muted,
                TextAlign::Leading,
                true,
                false,
            );
        } else {
            for (idx, t) in recent.iter().enumerate() {
                let ry = list_y + idx as f32 * row_h;
                let row_rect = FRect::new(rcx, ry, rcw, row_h);
                let hov = interaction.hover_id.as_deref() == Some(&format!("cb_recent_task:{}", t.id));
                if hov {
                    p.fill_rounded_rect(
                        row_rect.inset(4.0, 4.0),
                        radius::BUTTON,
                        if dark {
                            Rgba::hex_alpha(0x38BDF8, 0.09)
                        } else {
                            pal.surface_raised
                        },
                    );
                }
                if idx > 0 {
                    if dark {
                        p.draw_line(
                            rcx + 16.0,
                            ry,
                            rcx + rcw - 16.0,
                            ry,
                            Rgba::hex_alpha(0xFFFFFF, 0.075),
                            1.0,
                            false,
                        );
                    } else {
                        paint_divider(p, pal, rcx + 16.0, ry, rcw - 32.0);
                    }
                }
                let st = if t.landed() {
                    StepStatus::Done
                } else {
                    StepStatus::Failed
                };
                paint_step_glyph(p, pal, rcx + 24.0, ry + row_h * 0.5, st, interaction.anim_time);
                p.draw_text(
                    &t.title,
                    FRect::new(rcx + 44.0, ry, (rcw - 156.0).max(80.0), row_h),
                    FontSpec::ui(font::BODY, FontWeight::Regular),
                    pal.ink,
                    TextAlign::Leading,
                    true,
                    false,
                );
                p.draw_text(
                    &format_duration(t.duration_secs(model.now_ms)),
                    FRect::new(rcx + rcw - 108.0, ry, 52.0, row_h),
                    FontSpec::mono(font::MONO_SIZE, FontWeight::Regular),
                    pal.ink_muted,
                    TextAlign::Trailing,
                    true,
                    false,
                );
                p.draw_text(
                    &format_ago(t.started_ms, model.now_ms),
                    FRect::new(rcx + rcw - 56.0, ry, 40.0, row_h),
                    FontSpec::mono(font::MONO_SIZE, FontWeight::Regular),
                    pal.ink_muted,
                    TextAlign::Trailing,
                    true,
                    false,
                );
                hits.push("cb_recent_task", &t.id, row_rect);
            }
        }
    }
}

fn paint_mini_bars(p: &Painter<'_>, x: f32, cy: f32, level: f32, speaking: bool, time: f64, color: Rgba) {
    let amp = if speaking {
        0.55 + 0.35 * (time * 8.0).sin().abs() as f32
    } else {
        (level * 4.2).clamp(0.18, 1.0)
    };
    let heights = [0.62_f32, 1.0, 0.72];
    for (i, h_mul) in heights.iter().enumerate() {
        let wave = if speaking {
            0.75 + 0.25 * (time * 10.0 + i as f64 * 1.4).sin().abs() as f32
        } else {
            1.0
        };
        let bh = (2.5 + 8.0 * amp * h_mul * wave).clamp(2.5, 11.0);
        p.fill_rounded_rect(FRect::new(x + i as f32 * 3.5, cy - bh * 0.5, 2.0, bh), 1.0, color);
    }
}

fn paint_hero_wave(p: &Painter<'_>, pal: &Palette, model: &AppModel, cx: f32, cy: f32, width: f32, time: f64) {
    let active = model.listening || model.live || model.voice_speaking;
    let amp_norm = if model.voice_speaking {
        0.48 + 0.22 * (time * 6.0).sin().abs() as f32
    } else if active {
        (model.mic_level as f32 * 4.0).clamp(0.08, 1.0)
    } else {
        0.0
    };
    let x0 = cx - width * 0.5;
    let segs = 28usize;
    let mut pts = Vec::with_capacity(segs + 1);
    for i in 0..=segs {
        let u = i as f32 / segs as f32;
        let x = x0 + u * width;
        let env = (-(u - 0.5).powi(2) * 18.0).exp();
        let mod_v = if active {
            (u * std::f32::consts::PI * 5.0 + time as f32 * 5.2).sin() * 0.55
                + (u * std::f32::consts::PI * 9.0 - time as f32 * 3.4).sin() * 0.45
        } else {
            0.0
        };
        let dy = if active {
            -env * (2.5 + 6.5 * amp_norm) * (0.35 + 0.65 * mod_v)
        } else {
            0.0
        };
        pts.push(Point2::new(x as f64, (cy + dy) as f64));
    }
    if pal.mode == ThemeMode::Dark {
        let glow_alpha = if active { 0.26 } else { 0.08 };
        let line_alpha = if active { 0.92 } else { 0.28 };
        p.draw_smooth_curve(&pts, VOXIS_BORDER_CYAN.with_alpha(glow_alpha), 5.0);
        // Split smoothly across cyan -> blue -> violet segments
        let mid_l = segs / 3;
        let mid_r = (segs * 2) / 3;
        p.draw_smooth_curve(&pts[..=mid_l], VOXIS_BORDER_CYAN.with_alpha(line_alpha), 1.6);
        p.draw_smooth_curve(&pts[mid_l..=mid_r], VOXIS_BORDER_BLUE.with_alpha(line_alpha), 1.6);
        p.draw_smooth_curve(&pts[mid_r..], VOXIS_BORDER_VIOLET.with_alpha(line_alpha), 1.6);
    } else {
        p.draw_smooth_curve(&pts, pal.accent.with_alpha(if active { 0.9 } else { 0.25 }), 1.5);
    }
}

fn paint_inline_waveform(p: &Painter<'_>, pal: &Palette, history: &[f32; 16], x: f32, cy: f32, max_w: f32) {
    let bars = history.len();
    let step = (max_w / bars as f32).clamp(4.0, 8.0);
    let total_w = bars as f32 * step;
    let sx = x + (max_w - total_w) * 0.5;
    for (i, &lv) in history.iter().enumerate() {
        let u = i as f32 / (bars - 1) as f32;
        let col = if pal.mode == ThemeMode::Dark {
            if u < 0.45 {
                VOXIS_BORDER_CYAN
            } else if u < 0.78 {
                VOXIS_BORDER_BLUE
            } else {
                VOXIS_BORDER_VIOLET
            }
        } else {
            pal.accent
        };
        let norm = (lv * 4.5).clamp(0.0, 1.0);
        let bh = 3.0 + norm * 13.0;
        p.fill_rounded_rect(
            FRect::new(sx + i as f32 * step, cy - bh * 0.5, 2.5, bh),
            1.25,
            col.with_alpha(0.35 + 0.65 * norm),
        );
    }
}

fn paint_prompt_chips(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    cx: f32,
    y: f32,
    cw: f32,
    interaction: &InteractionState,
) -> f32 {
    let spec = FontSpec::ui(font::LABEL, FontWeight::Medium);
    let gap = 8.0;
    let chip_h = 32.0;
    let mut rows: Vec<Vec<(&'static str, f32)>> = vec![Vec::new()];
    let mut row_w = 0.0;

    for chip in PROMPT_CHIPS {
        let (tw, _) = p.engine.measure_text(chip, spec, (cw - 32.0).max(80.0), false);
        let chip_w = (((tw + 32.0) / 4.0).ceil() * 4.0).min(cw);
        if row_w > 0.0 && row_w + gap + chip_w > cw {
            rows.push(vec![(chip, chip_w)]);
            row_w = chip_w;
        } else {
            row_w = if row_w > 0.0 { row_w + gap + chip_w } else { chip_w };
            rows.last_mut().unwrap().push((chip, chip_w));
        }
    }

    let mut cy = y;
    for row in rows {
        let total_w: f32 = row.iter().map(|(_, w)| *w).sum::<f32>() + (row.len().saturating_sub(1) as f32) * gap;
        let mut rx = cx + (cw - total_w) * 0.5;
        for (chip, chip_w) in row {
            let r = FRect::new(rx, cy, chip_w, chip_h);
            let hov = interaction.hover_id.as_deref() == Some(&format!("cb_prompt_chip:{chip}"));
            let dark = pal.mode == ThemeMode::Dark;
            if dark {
                p.fill_rounded_rect(
                    r,
                    radius::BUTTON,
                    if hov { Rgba::hex(0x0E1624) } else { Rgba::hex(0x070A0F) },
                );
                p.stroke_voxis_border(
                    r,
                    radius::BUTTON,
                    pal,
                    if hov { 1.25 } else { 1.0 },
                    if hov { 1.0 } else { 0.85 },
                    false,
                );
            } else {
                p.fill_rounded_rect(r, radius::BUTTON, if hov { pal.accent_soft } else { pal.surface });
                p.stroke_rounded_rect(
                    r,
                    radius::BUTTON,
                    if hov { pal.accent } else { pal.hairline_strong },
                    if hov { 1.1 } else { 0.85 },
                );
            }
            p.draw_text(
                chip,
                r,
                spec,
                if hov && !dark { pal.accent_text } else { pal.ink },
                TextAlign::Center,
                true,
                false,
            );
            hits.push("cb_prompt_chip", chip, r);
            rx += chip_w + gap;
        }
        cy += chip_h + 8.0;
    }
    cy - 8.0
}

// ============================================================================
// Zone 4: Bottom Pinned Composer Bar
// ============================================================================

fn paint_composer_bar(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    w: f32,
    h: f32,
    cx: f32,
    cw: f32,
    composer_h: f32,
    interaction: &InteractionState,
) {
    let dark = pal.mode == ThemeMode::Dark;
    let bar_y = h - composer_h;
    p.fill_rect(
        FRect::new(0.0, bar_y, w, composer_h),
        if dark { Rgba::hex(0x04060A) } else { pal.surface },
    );
    if dark {
        p.draw_line(0.0, bar_y, w, bar_y, Rgba::hex_alpha(0xFFFFFF, 0.08), 1.0, false);
    } else {
        paint_divider(p, pal, 0.0, bar_y, w);
    }

    let box_rect = FRect::new(cx, bar_y + 12.0, cw, composer_h - 24.0);
    let ask_focused = model.active_field == ActiveField::CommandAsk;
    if dark {
        p.fill_rounded_rect(box_rect, radius::POPOVER, Rgba::hex(0x070A0F));
        p.stroke_voxis_border(
            box_rect,
            radius::POPOVER,
            pal,
            if ask_focused { 1.4 } else { 1.15 },
            if ask_focused { 1.0 } else { 0.86 },
            false,
        );
    } else {
        p.fill_rounded_rect(box_rect, radius::POPOVER, pal.surface_raised);
        p.stroke_rounded_rect(
            box_rect,
            radius::POPOVER,
            if ask_focused { pal.accent } else { pal.hairline_strong },
            if ask_focused { 1.5 } else { 0.9 },
        );
    }

    // Input row (top 48dp of composer box; inner controls sit on 8dp inset -> 16 - 8 = 8dp radius)
    let input_row_h = 48.0;
    let mic_cx = box_rect.x + 24.0;
    let mic_cy = box_rect.y + input_row_h * 0.5;
    let mic_rect = FRect::new(mic_cx - 16.0, mic_cy - 16.0, 32.0, 32.0);
    let mic_hov = interaction.hover_id.as_deref() == Some("cb_toggle_mic:");

    if model.listening {
        p.fill_circle(mic_cx, mic_cy, 16.0, pal.sky.with_alpha(0.22));
        p.fill_circle(mic_cx, mic_cy, 12.0, pal.sky);
        p.draw_icon(
            IconKind::Mic,
            FRect::new(mic_cx - 7.0, mic_cy - 7.0, 14.0, 14.0),
            Rgba::hex(0x04080E),
        );
    } else if dark {
        if mic_hov {
            p.fill_circle(mic_cx, mic_cy, 14.0, Rgba::hex_alpha(0x38BDF8, 0.14));
        }
        p.draw_icon(
            IconKind::Mic,
            FRect::new(mic_cx - 7.0, mic_cy - 7.0, 14.0, 14.0),
            if mic_hov { pal.sky } else { pal.ink_muted },
        );
    } else {
        p.fill_circle(
            mic_cx,
            mic_cy,
            14.0,
            if mic_hov {
                pal.accent.with_alpha(0.20)
            } else {
                pal.accent_soft
            },
        );
        p.stroke_circle(mic_cx, mic_cy, 14.0, pal.accent, 1.3);
        p.draw_icon(
            IconKind::Mic,
            FRect::new(mic_cx - 7.0, mic_cy - 7.0, 14.0, 14.0),
            pal.accent,
        );
    }
    hits.push("cb_toggle_mic", "", mic_rect);

    // Send button on right (nested radius: outer 16 - pad 8 = 8)
    let send_w = 80.0;
    let send_h = 32.0;
    let send_rect = FRect::new(
        box_rect.x + box_rect.w - send_w - 8.0,
        box_rect.y + (input_row_h - send_h) * 0.5,
        send_w,
        send_h,
    );
    let can_send = !model.draft.text.trim().is_empty();
    let send_hov = interaction.hover_id.as_deref() == Some("cb_submit_ask:");
    if dark {
        if can_send {
            let stops = [
                (
                    0.0,
                    if send_hov {
                        Rgba::hex(0x38BDF8)
                    } else {
                        Rgba::hex(0x0EA5E9)
                    },
                ),
                (
                    1.0,
                    if send_hov {
                        Rgba::hex(0x3B82F6)
                    } else {
                        Rgba::hex(0x2563EB)
                    },
                ),
            ];
            p.fill_gradient_rect_stops(
                send_rect,
                radius::BUTTON,
                &stops,
                send_rect.x + send_rect.w,
                send_rect.y,
            );
            p.draw_icon(
                IconKind::Send,
                FRect::new(send_rect.x + 12.0, send_rect.y + 9.0, 14.0, 14.0),
                Rgba::hex(0xFFFFFF),
            );
            p.draw_text(
                "Send",
                FRect::new(send_rect.x + 30.0, send_rect.y, send_rect.w - 38.0, send_rect.h),
                FontSpec::ui(font::LABEL, FontWeight::Medium),
                Rgba::hex(0xFFFFFF),
                TextAlign::Leading,
                true,
                false,
            );
            hits.push("cb_submit_ask", "", send_rect);
        } else {
            p.fill_rounded_rect(send_rect, radius::BUTTON, Rgba::hex(0x0E131B));
            p.stroke_rounded_rect(send_rect, radius::BUTTON, Rgba::hex_alpha(0xFFFFFF, 0.14), 0.9);
            p.draw_icon(
                IconKind::Send,
                FRect::new(send_rect.x + 12.0, send_rect.y + 9.0, 14.0, 14.0),
                pal.ink_subtle,
            );
            p.draw_text(
                "Send",
                FRect::new(send_rect.x + 30.0, send_rect.y, send_rect.w - 38.0, send_rect.h),
                FontSpec::ui(font::LABEL, FontWeight::Medium),
                pal.ink_subtle,
                TextAlign::Leading,
                true,
                false,
            );
        }
    } else {
        paint_primary_button(
            p,
            pal,
            hits,
            send_rect,
            "Send",
            "cb_submit_ask",
            "",
            !can_send,
            send_hov,
        );
    }

    // Text input field between Mic and Send
    let tf_rect = FRect::new(
        box_rect.x + 48.0,
        box_rect.y + 5.0,
        (send_rect.x - (box_rect.x + 48.0) - 8.0).max(80.0),
        input_row_h - 10.0,
    );
    let tf_spec = FontSpec::ui(font::BODY, FontWeight::Regular);
    let shown = model.draft.display_text();
    let tf_clip = D2D_RECT_F {
        left: tf_rect.x,
        top: tf_rect.y,
        right: tf_rect.x + tf_rect.w,
        bottom: tf_rect.y + tf_rect.h,
    };
    unsafe {
        p.rt.PushAxisAlignedClip(&tf_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }
    if shown.is_empty() {
        p.draw_text(
            "Ask Voxis or give a command",
            FRect::new(tf_rect.x + 2.0, tf_rect.y, tf_rect.w - 4.0, tf_rect.h),
            tf_spec,
            pal.ink_subtle,
            TextAlign::Leading,
            true,
            false,
        );
        if ask_focused && interaction.caret_visible {
            p.draw_line(
                tf_rect.x + 2.0,
                tf_rect.y + 7.0,
                tf_rect.x + 2.0,
                tf_rect.y + tf_rect.h - 7.0,
                pal.accent,
                1.5,
                false,
            );
        }
    } else {
        let before: String = shown.chars().take(model.draft.cursor_char).collect();
        let (before_w, _) = p.engine.measure_text(&before, tf_spec, 4000.0, false);
        let scroll_x = (before_w - (tf_rect.w - 10.0)).max(0.0);
        let (full_w, _) = p.engine.measure_text(&shown, tf_spec, 4000.0, false);
        p.draw_text(
            &shown,
            FRect::new(tf_rect.x + 2.0 - scroll_x, tf_rect.y, full_w + 16.0, tf_rect.h),
            tf_spec,
            pal.ink,
            TextAlign::Leading,
            true,
            false,
        );
        if ask_focused && interaction.caret_visible {
            let caret_x = (tf_rect.x + 2.0 + before_w - scroll_x).clamp(tf_rect.x + 2.0, tf_rect.x + tf_rect.w - 2.0);
            p.draw_line(
                caret_x,
                tf_rect.y + 7.0,
                caret_x,
                tf_rect.y + tf_rect.h - 7.0,
                pal.accent,
                1.5,
                false,
            );
        }
    }
    unsafe {
        p.rt.PopAxisAlignedClip();
    }
    hits.push("field_ask", "", tf_rect);

    // Bottom sub-row (32dp) inside composer box: Talk shortcut keycap + Live toggle switch
    let sub_y = box_rect.y + input_row_h;
    paint_divider(p, pal, box_rect.x + 12.0, sub_y, box_rect.w - 24.0);

    let talk_disp = if model.settings.companion.talk.eq_ignore_ascii_case("ctrl+space") {
        "Ctrl+Space".to_string()
    } else {
        CompanionSettings::display_shortcut(&model.settings.companion.talk)
    };
    let kc_w = paint_keycap(p, pal, box_rect.x + 12.0, sub_y + 6.0, &talk_disp, true);
    p.draw_text(
        "to talk",
        FRect::new(box_rect.x + 20.0 + kc_w, sub_y, 64.0, 32.0),
        FontSpec::ui(font::CAPTION, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );

    // Right side of sub-row: Live toggle
    let switch_x = box_rect.x + box_rect.w - 46.0;
    let switch_y = sub_y + 7.0;
    paint_switch(
        p,
        pal,
        hits,
        switch_x,
        switch_y,
        model.live,
        "cb_toggle_live",
        "",
        false,
    );

    let live_lbl_w = 28.0;
    let live_lbl_x = switch_x - live_lbl_w - 8.0;
    p.draw_text(
        "Live",
        FRect::new(live_lbl_x, sub_y, live_lbl_w, 32.0),
        FontSpec::ui(font::CAPTION, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    p.fill_circle(
        live_lbl_x - 8.0,
        sub_y + 16.0,
        3.0,
        if model.live {
            if dark { pal.sky } else { pal.live }
        } else {
            pal.ink_subtle
        },
    );

    if cw >= 360.0 {
        let detail_x = box_rect.x + 88.0 + kc_w;
        let detail_w = (live_lbl_x - 20.0 - detail_x).max(0.0);
        let audio_active = model.listening || model.live || model.voice_speaking;
        if audio_active && detail_w >= 80.0 {
            paint_inline_waveform(p, pal, &model.mic_history, detail_x, sub_y + 16.0, detail_w.min(136.0));
        } else if detail_w > 60.0 {
            let detail = if model.live {
                model.live_detail.as_deref().unwrap_or("Listening and watching")
            } else {
                "Talk while Voxis watches"
            };
            p.draw_text(
                detail,
                FRect::new(detail_x, sub_y, detail_w, 32.0),
                FontSpec::ui(font::CAPTION, FontWeight::Regular),
                pal.ink_subtle,
                TextAlign::Trailing,
                true,
                false,
            );
        }
    }
}

// ============================================================================
// Event Handling
// ============================================================================

pub fn handle_command_box_event(model: &mut AppModel, ev: &ViewEvent) -> bool {
    match ev {
        ViewEvent::Click { id, arg, .. } => {
            model.active_field = if *id == "field_ask" {
                ActiveField::CommandAsk
            } else {
                ActiveField::None
            };
            model.draft.focused = model.active_field == ActiveField::CommandAsk;
            match *id {
                "field_ask" => {}
                "cb_open_settings" => model.push_cmd(UiCommand::OpenSettings(None)),
                "cb_open_models" => model.push_cmd(UiCommand::OpenSettings(Some(SettingsTab::Models))),
                "cb_open_shortcuts" => model.push_cmd(UiCommand::OpenSettings(Some(SettingsTab::Shortcuts))),
                "cb_open_privacy" => model.push_cmd(UiCommand::OpenSettings(Some(SettingsTab::Privacy))),
                "cb_toggle_maximize" => model.push_cmd(UiCommand::ToggleMaximize),
                "cb_enable_drive" => {
                    model.drive_consent_prompt = false;
                    model.push_cmd(UiCommand::EnableDrive);
                }
                "cb_cancel_drive" => {
                    model.drive_consent_prompt = false;
                    model.push_cmd(UiCommand::DismissDrivePrompt);
                }
                "cb_switch_to_drive" => {
                    if model.settings.drive_consent {
                        model.push_cmd(UiCommand::SetMode(Mode::Drive));
                    } else {
                        model.drive_consent_prompt = true;
                    }
                }
                "cb_open_history" => model.push_cmd(UiCommand::OpenHistory),
                "cb_retry_connect" => model.push_cmd(UiCommand::RetryConnect),
                "cb_accept_offer" => model.push_cmd(UiCommand::AcceptModelOffer),
                "cb_toggle_mic" => model.push_cmd(UiCommand::ToggleListening),
                "cb_submit_ask" => {
                    let q = model.draft.text.trim().to_string();
                    if !q.is_empty() {
                        model.draft.set_text("");
                        model.push_cmd(UiCommand::Ask { text: q, replay: false });
                    }
                }
                "cb_prompt_chip" => {
                    let q = arg.trim().to_string();
                    if !q.is_empty() {
                        model.push_cmd(UiCommand::Ask { text: q, replay: false });
                    }
                }
                "cb_toggle_live" => {
                    let next = !model.live;
                    model.push_cmd(UiCommand::SetLive(next));
                }
                "cb_mode" => {
                    if let Some(mode) = Mode::parse(arg) {
                        if mode == Mode::Drive && !model.settings.drive_consent {
                            model.drive_consent_prompt = true;
                        } else {
                            model.drive_consent_prompt = false;
                            model.push_cmd(UiCommand::SetMode(mode));
                        }
                    }
                }
                "cb_dismiss_talk_note" => {
                    model.talk_moved_note = None;
                }
                "cb_dismiss_update" => {
                    model.update.banner_note = None;
                }
                "cb_open_update" => {
                    if model.update.staged_path.is_some() {
                        if let Some(u) = model.update.notes_url.clone() {
                            model.push_cmd(UiCommand::OpenExternalUrl(u));
                        }
                    } else if model.update.latest_version.is_some() {
                        if !model.update.checking {
                            model.push_cmd(UiCommand::DownloadAndStageUpdate);
                        }
                    } else {
                        model.push_cmd(UiCommand::CheckForUpdates);
                    }
                }
                "cb_dismiss_answer" => {
                    model.answer = None;
                    model.answer_note = None;
                    model.answer_is_problem = false;
                }
                "cb_copy_answer" => model.push_cmd(UiCommand::CopyAnswer),
                "cb_insert_answer" => model.push_cmd(UiCommand::InsertAnswer),
                "cb_speak_answer" => model.push_cmd(UiCommand::SpeakAnswer),
                "cb_copy_report" => model.push_cmd(UiCommand::CopyDiagnosticReport),
                "cb_stop" => model.push_cmd(UiCommand::StopTask),
                "cb_recent_task" => {
                    model.history_selection = Some(arg.clone());
                    model.push_cmd(UiCommand::OpenHistory);
                }
                "cb_quit" => model.push_cmd(UiCommand::QuitApp),
                _ => return false,
            }
            true
        }
        ViewEvent::KeyDown { vk, ctrl, .. } => {
            if *vk == 0x7A {
                // VK_F11
                model.push_cmd(UiCommand::ToggleMaximize);
                return true;
            }
            if *vk == 0x0D && model.active_field == ActiveField::CommandAsk {
                let q = model.draft.text.trim().to_string();
                if !q.is_empty() {
                    model.draft.set_text("");
                    model.push_cmd(UiCommand::Ask { text: q, replay: false });
                    return true;
                }
            }
            if *vk == 0x1B {
                model.command_box_open = false;
                return true;
            }
            if model.active_field == ActiveField::CommandAsk {
                return handle_text_key(&mut model.draft, *vk, *ctrl);
            }
            false
        }
        ViewEvent::Char { ch } => {
            if model.active_field == ActiveField::CommandAsk {
                return handle_text_char(&mut model.draft, *ch);
            }
            false
        }
        ViewEvent::LostFocus => {
            model.active_field = ActiveField::None;
            model.draft.focused = false;
            true
        }
        ViewEvent::Closed => {
            model.command_box_open = false;
            true
        }
    }
}

pub fn render_command_box_surface(
    engine: &D2DEngine,
    model: &AppModel,
    pal: &Palette,
    scale: f32,
) -> Result<RenderSurface, String> {
    let h = measure_command_box_height(model);
    let mut hits = HitMap::default();
    let mut inter = InteractionState::default();
    render_offscreen(engine, COMMAND_BOX_WIDTH, h, scale, |p| {
        paint_command_box(p, pal, &mut hits, model, COMMAND_BOX_WIDTH, h, &mut inter);
    })
}

fn idle_subtitle_text(model: &AppModel) -> String {
    if model.status == ConnectionStatus::Connected {
        model.sending_text()
    } else {
        "Ask a question, speak, or pick a prompt below".to_string()
    }
}

fn mode_pill_text(model: &AppModel) -> &'static str {
    let scripted = provider_by_name(&model.settings.provider).scripted();
    if scripted && model.settings.mode != Mode::Guide {
        return "Demo model: plans actions without clicking";
    }
    match model.settings.mode {
        Mode::DryRun => "Preview mode: plans actions and clicks nothing",
        Mode::Background => "App mode: acts in your chosen app and pauses before risky actions",
        Mode::Drive => "Control mode: acts continuously across your screen",
        Mode::Guide => "Guide mode: highlights where to click while you stay in control",
    }
}
