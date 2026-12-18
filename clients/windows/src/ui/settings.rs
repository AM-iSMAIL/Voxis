//! Settings window (`700x520` 7 tabs: General, Voice, Models, Safety, Shortcuts,
//! Privacy, About), matching `SettingsView.swift`.

use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE;

use super::controls::{
    InteractionState, ViewEvent, format_vk_shortcut, handle_text_char, handle_text_key, paint_card, paint_divider,
    paint_dropdown_menu, paint_keycap, paint_link_button, paint_picker_pill, paint_primary_button, paint_scrollbar,
    paint_secondary_button, paint_section_header, paint_segmented, paint_switch, render_offscreen,
};
use super::model::{ActiveField, AppModel, ConnectionStatus, KeyCheckPhase, SettingsTab, UiCommand};
use super::render::{D2DEngine, FRect, FontSpec, FontWeight, HitMap, IconKind, Painter, RenderSurface, TextAlign};
use super::store::{
    APP_VERSION, CLOUD_VOICES, CaptureMode, CompanionSettings, DiagnosticReport, Disclosure, LOCAL_SPEECH_MODELS,
    ModelPicks, PROVIDERS, SpeechModelState, VoiceEngine, all_key_accounts, provider_by_name,
};
use super::theme::{BuddyState, Palette, buddy::CursorSpeed, font, radius};
use crate::readiness_core::MicConsent;

pub const SETTINGS_WIDTH: f32 = 700.0;
pub const SETTINGS_HEIGHT: f32 = 520.0;

fn tab_icon(t: SettingsTab) -> IconKind {
    match t {
        SettingsTab::General => IconKind::Gear,
        SettingsTab::Voice => IconKind::Mic,
        SettingsTab::Models => IconKind::Cpu,
        SettingsTab::Safety => IconKind::Shield,
        SettingsTab::Shortcuts => IconKind::Keyboard,
        SettingsTab::Privacy => IconKind::Lock,
        SettingsTab::About => IconKind::Info,
    }
}

pub fn paint_settings(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    w: f32,
    h: f32,
    interaction: &mut InteractionState,
) {
    p.fill_rect(FRect::new(0.0, 0.0, w, h), pal.canvas);

    // 1. Top 7-tab strip (58dp high)
    let tab_bar_h = 58.0;
    p.fill_rect(FRect::new(0.0, 0.0, w, tab_bar_h), pal.surface);
    paint_divider(p, pal, 0.0, tab_bar_h, w);

    let tab_w = 88.0;
    let total_tabs_w = tab_w * SettingsTab::ALL.len() as f32;
    let start_x = ((w - total_tabs_w) * 0.5).max(16.0);
    for (idx, &tab) in SettingsTab::ALL.iter().enumerate() {
        let tr = FRect::new(start_x + idx as f32 * tab_w, 6.0, tab_w - 4.0, 46.0);
        let active = model.settings_tab == tab;
        if active {
            p.fill_rounded_rect(tr, radius::BUTTON, pal.surface_raised);
            p.stroke_rounded_rect(tr, radius::BUTTON, pal.hairline_strong, 0.75);
        }
        let fg = if active { pal.accent } else { pal.ink_muted };
        p.draw_icon(
            tab_icon(tab),
            FRect::new(tr.x + (tr.w - 15.0) * 0.5, tr.y + 7.0, 15.0, 15.0),
            fg,
        );
        p.draw_text(
            tab.label(),
            FRect::new(tr.x + 2.0, tr.y + 24.0, tr.w - 4.0, 18.0),
            FontSpec::ui(
                font::CAPTION,
                if active {
                    FontWeight::Semibold
                } else {
                    FontWeight::Medium
                },
            ),
            if active { pal.ink } else { pal.ink_muted },
            TextAlign::Center,
            true,
            false,
        );
        hits.push("set_tab", tab.label(), tr);
    }

    // 2. Scrollable tab body
    let body_top = tab_bar_h + 16.0;
    let x = 28.0;
    let cw = w - 56.0;
    let mut y = body_top - interaction.scroll_y;
    let mut anchor_menu: Option<(&'static str, FRect)> = None;
    let mut body_hits = HitMap::default();
    let clip_top = tab_bar_h + 1.0;
    let body_clip = D2D_RECT_F {
        left: 0.0,
        top: clip_top,
        right: w,
        bottom: h,
    };
    unsafe {
        p.rt.PushAxisAlignedClip(&body_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }

    match model.settings_tab {
        SettingsTab::General => {
            y = paint_general_tab(p, pal, &mut body_hits, model, x, y, cw);
        }
        SettingsTab::Voice => {
            y = paint_voice_tab(p, pal, &mut body_hits, model, x, y, cw, &mut anchor_menu);
        }
        SettingsTab::Models => {
            y = paint_models_tab(p, pal, &mut body_hits, model, x, y, cw, interaction, &mut anchor_menu);
        }
        SettingsTab::Safety => {
            y = paint_safety_tab(p, pal, &mut body_hits, model, x, y, cw);
        }
        SettingsTab::Shortcuts => {
            y = paint_shortcuts_tab(p, pal, &mut body_hits, model, x, y, cw);
        }
        SettingsTab::Privacy => {
            y = paint_privacy_tab(p, pal, &mut body_hits, model, x, y, cw, interaction, &mut anchor_menu);
        }
        SettingsTab::About => {
            y = paint_about_tab(p, pal, &mut body_hits, model, x, y, cw);
        }
    }
    unsafe {
        p.rt.PopAxisAlignedClip();
    }
    for mut r in body_hits.regions {
        if r.rect.y + r.rect.h > clip_top && r.rect.y < h {
            if r.rect.y < clip_top {
                let cut = clip_top - r.rect.y;
                r.rect.y = clip_top;
                r.rect.h = (r.rect.h - cut).max(0.0);
            }
            hits.regions.push(r);
        }
    }

    if let Some((kind, anchor)) = anchor_menu
        && model.dropdown_open == Some(kind)
    {
        match kind {
            "set_provider_dd" => {
                let items: Vec<(&str, &str)> = PROVIDERS.iter().map(|pr| (pr.name, pr.name)).collect();
                paint_dropdown_menu(
                    p,
                    pal,
                    hits,
                    anchor,
                    &items,
                    &model.settings.provider,
                    "set_pick_provider",
                );
            }
            "set_model_dd" => {
                let choices = model_dropdown_choices(model);
                let items: Vec<(&str, &str)> = choices.iter().map(|s| (s.as_str(), s.as_str())).collect();
                paint_dropdown_menu(p, pal, hits, anchor, &items, &model.settings.model, "set_pick_model");
            }
            "set_mic_dd" => {
                let mut items: Vec<(&str, &str)> = vec![("", "System default microphone")];
                for d in &model.audio_devices {
                    items.push((d.as_str(), d.as_str()));
                }
                let sel = model.settings.companion.microphone_uid.as_deref().unwrap_or("");
                paint_dropdown_menu(p, pal, hits, anchor, &items, sel, "set_pick_mic");
            }
            "set_voice_dd" => {
                if model.settings.voice_engine == VoiceEngine::OpenAI {
                    let items: Vec<(&str, &str)> = CLOUD_VOICES.iter().map(|v| (*v, *v)).collect();
                    paint_dropdown_menu(
                        p,
                        pal,
                        hits,
                        anchor,
                        &items,
                        &model.settings.voice_name,
                        "set_pick_voice",
                    );
                } else {
                    let mut items: Vec<(&str, &str)> = vec![("", "Default Windows voice")];
                    for v in &model.voices {
                        items.push((v.as_str(), v.as_str()));
                    }
                    paint_dropdown_menu(
                        p,
                        pal,
                        hits,
                        anchor,
                        &items,
                        &model.settings.voice_name,
                        "set_pick_voice",
                    );
                }
            }
            "set_app_dd" => {
                let items: Vec<(&str, &str)> = model.app_choices.iter().map(|s| (s.as_str(), s.as_str())).collect();
                paint_dropdown_menu(
                    p,
                    pal,
                    hits,
                    anchor,
                    &items,
                    &model.settings.private_app,
                    "set_pick_private_app",
                );
            }
            _ => {}
        }
    }

    interaction.content_h = y + interaction.scroll_y + 24.0;
    paint_scrollbar(
        p,
        pal,
        w - 8.0,
        body_top,
        h - body_top - 12.0,
        interaction.scroll_y,
        (interaction.content_h - body_top).max(h - body_top),
    );
}

fn paint_general_tab(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    y = paint_section_header(p, pal, hits, x, y, w, "BEHAVIOUR", None) + 4.0;
    let c1 = FRect::new(x, y, w, 128.0);
    paint_card(p, pal, c1, radius::CARD, false, None);

    p.draw_text(
        "Buddy flight speed",
        FRect::new(c1.x + 14.0, c1.y + 10.0, 180.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_segmented(
        p,
        pal,
        hits,
        FRect::new(c1.x + c1.w - 234.0, c1.y + 8.0, 220.0, 26.0),
        &[
            ("slow", "Slow", true),
            ("normal", "Normal", true),
            ("fast", "Fast", true),
        ],
        model.settings.cursor_speed.as_str(),
        "set_cursor_speed",
    );
    paint_divider(p, pal, c1.x + 14.0, c1.y + 42.0, c1.w - 28.0);
    p.draw_text(
        "Show the Drop buddy",
        FRect::new(c1.x + 14.0, c1.y + 52.0, 280.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c1.x + c1.w - 48.0,
        c1.y + 54.0,
        model.settings.show_buddy,
        "set_toggle_buddy",
        "",
        false,
    );
    paint_divider(p, pal, c1.x + 14.0, c1.y + 84.0, c1.w - 28.0);
    p.draw_text(
        "Follow my cursor when idle",
        FRect::new(c1.x + 14.0, c1.y + 94.0, 280.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c1.x + c1.w - 48.0,
        c1.y + 96.0,
        model.settings.follow_cursor,
        "set_toggle_follow",
        "",
        false,
    );
    y += 142.0;

    y = paint_section_header(p, pal, hits, x, y, w, "DRAWING ON SCREEN", None) + 4.0;
    let c2 = FRect::new(x, y, w, 86.0);
    paint_card(p, pal, c2, radius::CARD, false, None);
    p.draw_text(
        "Show highlights and step rings during Guide runs",
        FRect::new(c2.x + 14.0, c2.y + 10.0, 380.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c2.x + c2.w - 48.0,
        c2.y + 12.0,
        model.settings.drawing_on,
        "set_toggle_drawing",
        "",
        false,
    );
    paint_divider(p, pal, c2.x + 14.0, c2.y + 42.0, c2.w - 28.0);
    p.draw_text(
        "Drawings currently visible",
        FRect::new(c2.x + 14.0, c2.y + 52.0, 380.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c2.x + c2.w - 48.0,
        c2.y + 54.0,
        model.settings.drawings_visible,
        "set_toggle_drawings_vis",
        "",
        false,
    );
    y += 100.0;

    y = paint_section_header(p, pal, hits, x, y, w, "STARTUP & SETUP", None) + 4.0;
    let c3 = FRect::new(x, y, w, 128.0);
    paint_card(p, pal, c3, radius::CARD, false, None);
    p.draw_text(
        "Open Voxis at login",
        FRect::new(c3.x + 14.0, c3.y + 10.0, 380.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c3.x + c3.w - 48.0,
        c3.y + 12.0,
        model.launch_at_login,
        "set_toggle_login",
        "",
        false,
    );
    paint_divider(p, pal, c3.x + 14.0, c3.y + 42.0, c3.w - 28.0);
    p.draw_text(
        "Check for updates daily",
        FRect::new(c3.x + 14.0, c3.y + 52.0, 380.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c3.x + c3.w - 48.0,
        c3.y + 54.0,
        model.settings.update_daily,
        "set_toggle_update_daily",
        "",
        false,
    );
    paint_divider(p, pal, c3.x + 14.0, c3.y + 84.0, c3.w - 28.0);
    p.draw_text(
        "First-run setup wizard",
        FRect::new(c3.x + 14.0, c3.y + 94.0, 280.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(c3.x + c3.w - 178.0, c3.y + 90.0, 164.0, 26.0),
        "Run onboarding again",
        None,
        "set_run_onboarding",
        "",
        false,
        false,
    );
    y + 136.0
}

fn paint_voice_tab(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
    anchor: &mut Option<(&'static str, FRect)>,
) -> f32 {
    y = paint_section_header(p, pal, hits, x, y, w, "MICROPHONE INPUT", None) + 4.0;
    let c1 = FRect::new(x, y, w, 48.0);
    paint_card(p, pal, c1, radius::CARD, false, None);
    p.draw_text(
        "Capture device",
        FRect::new(c1.x + 14.0, c1.y + 12.0, 150.0, 24.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    let mic_lbl = model
        .settings
        .companion
        .microphone_uid
        .as_deref()
        .unwrap_or("System default microphone");
    let mr = FRect::new(c1.x + 170.0, c1.y + 9.0, c1.w - 266.0, 30.0);
    paint_picker_pill(p, pal, hits, mr, mic_lbl, "set_toggle_mic_dd", "", false);
    if model.dropdown_open == Some("set_mic_dd") {
        *anchor = Some(("set_mic_dd", mr));
    }
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(c1.x + c1.w - 86.0, c1.y + 10.0, 72.0, 28.0),
        "Refresh",
        None,
        "set_refresh_audio",
        "",
        false,
        false,
    );
    y += 62.0;

    y = paint_section_header(p, pal, hits, x, y, w, "SPEECH TO TEXT", None) + 4.0;
    let c2_h = 46.0 + LOCAL_SPEECH_MODELS.len() as f32 * 38.0;
    let c2 = FRect::new(x, y, w, c2_h);
    paint_card(p, pal, c2, radius::CARD, false, None);
    p.draw_text(
        "Transcribe on this PC (keeps Live mode off)",
        FRect::new(c2.x + 14.0, c2.y + 10.0, 380.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c2.x + c2.w - 48.0,
        c2.y + 12.0,
        model.settings.voice_local,
        "set_toggle_voice_local",
        "",
        false,
    );
    for (idx, m) in LOCAL_SPEECH_MODELS.iter().enumerate() {
        let ry = c2.y + 44.0 + idx as f32 * 38.0;
        paint_divider(p, pal, c2.x + 14.0, ry, c2.w - 28.0);
        let st = model.speech_install.state(m.id);
        let sel = model.settings.speech_model == m.id && st == SpeechModelState::Ready;
        p.draw_text(
            &format!("{} ({}) — {}", m.name, m.size, m.note),
            FRect::new(c2.x + 14.0, ry, c2.w - 140.0, 38.0),
            FontSpec::ui(
                font::CALLOUT,
                if sel { FontWeight::Semibold } else { FontWeight::Regular },
            ),
            pal.ink,
            TextAlign::Leading,
            true,
            false,
        );
        let br = FRect::new(c2.x + c2.w - 114.0, ry + 7.0, 100.0, 24.0);
        match st {
            SpeechModelState::Ready => {
                if sel {
                    paint_link_button(p, pal, hits, br, "Remove", "set_remove_speech", m.id, true);
                } else {
                    paint_secondary_button(
                        p,
                        pal,
                        hits,
                        br,
                        "Select",
                        None,
                        "set_select_speech",
                        m.id,
                        false,
                        false,
                    );
                }
            }
            SpeechModelState::Downloading(_) => {
                paint_secondary_button(p, pal, hits, br, "Cancel", None, "set_cancel_speech", "", false, false);
            }
            _ => {
                paint_secondary_button(
                    p,
                    pal,
                    hits,
                    br,
                    "Install",
                    None,
                    "set_install_speech",
                    m.id,
                    !model.speech_install.available || model.speech_install.needs_runtime,
                    false,
                );
            }
        }
    }
    y += c2_h + 14.0;

    y = paint_section_header(p, pal, hits, x, y, w, "SPOKEN REPLIES", None) + 4.0;
    let c3 = FRect::new(x, y, w, 134.0);
    paint_card(p, pal, c3, radius::CARD, false, None);
    p.draw_text(
        "Read answers out loud",
        FRect::new(c3.x + 14.0, c3.y + 10.0, 280.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c3.x + c3.w - 48.0,
        c3.y + 12.0,
        model.settings.voice_on,
        "set_toggle_voice_on",
        "",
        false,
    );
    paint_divider(p, pal, c3.x + 14.0, c3.y + 42.0, c3.w - 28.0);
    paint_segmented(
        p,
        pal,
        hits,
        FRect::new(c3.x + 14.0, c3.y + 52.0, 196.0, 26.0),
        &[("system", "Windows TTS", true), ("openai", "OpenAI TTS", true)],
        model.settings.voice_engine.as_str(),
        "set_voice_engine",
    );
    let v_lbl = if model.settings.voice_name.is_empty() {
        if model.settings.voice_engine == VoiceEngine::OpenAI {
            "alloy"
        } else {
            "Default Windows voice"
        }
    } else {
        &model.settings.voice_name
    };
    let vr = FRect::new(c3.x + 222.0, c3.y + 50.0, c3.w - 236.0, 30.0);
    paint_picker_pill(p, pal, hits, vr, v_lbl, "set_toggle_voice_dd", "", false);
    if model.dropdown_open == Some("set_voice_dd") {
        *anchor = Some(("set_voice_dd", vr));
    }
    paint_divider(p, pal, c3.x + 14.0, c3.y + 88.0, c3.w - 28.0);
    let rate_tag = if model.settings.voice_rate < 0.35 {
        "slow"
    } else if model.settings.voice_rate > 0.65 {
        "fast"
    } else {
        "normal"
    };
    paint_segmented(
        p,
        pal,
        hits,
        FRect::new(c3.x + 14.0, c3.y + 98.0, 210.0, 26.0),
        &[
            ("slow", "Slow", true),
            ("normal", "Normal", true),
            ("fast", "Fast", true),
        ],
        rate_tag,
        "set_voice_rate",
    );
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(c3.x + c3.w - 156.0, c3.y + 97.0, 142.0, 28.0),
        "Play a test reply",
        Some(IconKind::Play),
        "set_play_test_reply",
        "",
        false,
        false,
    );
    y + 144.0
}

fn model_dropdown_choices(model: &AppModel) -> Vec<String> {
    if let Some(detected) = model.detected_models.get(&model.settings.provider)
        && !detected.is_empty()
    {
        return detected.clone();
    }
    let info = provider_by_name(&model.settings.provider);
    let picks = ModelPicks::shared();
    let mut out = Vec::new();
    let mut push_unique = |s: &str| {
        let trimmed = s.trim();
        if !trimmed.is_empty() && !out.iter().any(|e: &String| e == trimmed) {
            out.push(trimmed.to_string());
        }
    };
    push_unique(info.default_model);
    if let Some(pp) = picks.providers.get(info.vendor) {
        if let Some(pk) = &pp.best_overall {
            push_unique(&pk.model);
        }
        if let Some(pk) = &pp.best_value {
            push_unique(&pk.model);
        }
        if let Some(pk) = &pp.best_local {
            push_unique(&pk.model);
        }
    }
    for row in &picks.models {
        if row.provider.eq_ignore_ascii_case(info.vendor) && row.safety_pct == Some(100) {
            push_unique(&row.model);
        }
    }
    push_unique(&model.settings.model);
    out
}

fn paint_models_tab(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
    interaction: &InteractionState,
    anchor: &mut Option<(&'static str, FRect)>,
) -> f32 {
    y = paint_section_header(p, pal, hits, x, y, w, "BRAIN & MODEL", None) + 4.0;
    let probe_line: Option<String> = if model.probing_models {
        Some("Auto-detecting best model...".into())
    } else {
        model.model_probe_note.clone()
    };
    let c1_h = if probe_line.is_some() { 194.0 } else { 174.0 };
    let c1 = FRect::new(x, y, w, c1_h);
    paint_card(p, pal, c1, radius::CARD, false, None);
    p.draw_text(
        "Brain WebSocket URL",
        FRect::new(c1.x + 14.0, c1.y + 12.0, 140.0, 24.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    let url_r = FRect::new(c1.x + 160.0, c1.y + 8.0, c1.w - 258.0, 30.0);
    let mut btf = model.settings_brain_field.clone();
    btf.focused = model.active_field == ActiveField::SettingsBrainUrl;
    btf.paint(
        p,
        url_r,
        voxis_client_core::protocol::DEFAULT_BRAIN_URL,
        true,
        pal,
        interaction.caret_visible,
    );
    hits.push("field_set_brain", "", url_r);
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(c1.x + c1.w - 90.0, c1.y + 9.0, 76.0, 28.0),
        if model.status == ConnectionStatus::Connected {
            "Reconnect"
        } else {
            "Connect"
        },
        None,
        "set_connect_brain",
        "",
        false,
        false,
    );
    paint_divider(p, pal, c1.x + 14.0, c1.y + 44.0, c1.w - 28.0);
    p.draw_text(
        "Auto-start bundled/local brain",
        FRect::new(c1.x + 14.0, c1.y + 52.0, 340.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c1.x + c1.w - 48.0,
        c1.y + 54.0,
        model.settings.auto_start_brain,
        "set_toggle_autostart",
        "",
        false,
    );
    paint_divider(p, pal, c1.x + 14.0, c1.y + 82.0, c1.w - 28.0);

    p.draw_text(
        "Provider",
        FRect::new(c1.x + 14.0, c1.y + 92.0, 58.0, 24.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    let pr = FRect::new(c1.x + 74.0, c1.y + 88.0, 128.0, 30.0);
    paint_picker_pill(
        p,
        pal,
        hits,
        pr,
        &model.settings.provider,
        "set_toggle_provider_dd",
        "",
        false,
    );
    if model.dropdown_open == Some("set_provider_dd") {
        *anchor = Some(("set_provider_dd", pr));
    }

    p.draw_text(
        "Model",
        FRect::new(c1.x + 212.0, c1.y + 92.0, 42.0, 24.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    let auto_w = 94.0;
    let pick_w = 56.0;
    let mr_w = (c1.w - 256.0 - 14.0 - auto_w - 6.0 - pick_w - 6.0).max(110.0);
    let mr = FRect::new(c1.x + 256.0, c1.y + 88.0, mr_w, 30.0);
    let mut mtf = model.settings_model_field.clone();
    mtf.focused = model.active_field == ActiveField::SettingsModel;
    mtf.paint(
        p,
        mr,
        provider_by_name(&model.settings.provider).default_model,
        true,
        pal,
        interaction.caret_visible,
    );
    hits.push("field_set_model", "", mr);

    let pick_r = FRect::new(mr.x + mr.w + 6.0, c1.y + 88.0, pick_w, 30.0);
    paint_secondary_button(
        p,
        pal,
        hits,
        pick_r,
        "Pick ▾",
        None,
        "set_toggle_model_dd",
        "",
        false,
        model.dropdown_open == Some("set_model_dd"),
    );
    if model.dropdown_open == Some("set_model_dd") {
        *anchor = Some(("set_model_dd", FRect::new(mr.x, mr.y, mr.w + 6.0 + pick_w, mr.h)));
    }

    let auto_r = FRect::new(pick_r.x + pick_r.w + 6.0, c1.y + 88.0, auto_w, 30.0);
    paint_secondary_button(
        p,
        pal,
        hits,
        auto_r,
        if model.probing_models {
            "Detecting..."
        } else {
            "Auto-detect"
        },
        None,
        "set_auto_detect_model",
        "",
        model.probing_models,
        false,
    );

    let picks_y = if let Some(note) = &probe_line {
        let note_col = if note.contains("failed") || note.starts_with("Save a ") || note.starts_with("No API key") {
            pal.danger
        } else if model.probing_models {
            pal.ink_muted
        } else {
            pal.ok_text
        };
        p.draw_text(
            note,
            FRect::new(c1.x + 14.0, c1.y + 123.0, c1.w - 28.0, 18.0),
            FontSpec::ui(font::CAPTION, FontWeight::Medium),
            note_col,
            TextAlign::Leading,
            true,
            false,
        );
        c1.y + 145.0
    } else {
        c1.y + 126.0
    };

    let picks = ModelPicks::shared();
    let prov_info = provider_by_name(&model.settings.provider);
    let has_verified_note = model.detected_models.contains_key(&model.settings.provider)
        || probe_line.as_deref().is_some_and(|n| n.starts_with("Verified"));
    let pick_text = if picks
        .providers
        .get(prov_info.vendor)
        .and_then(|pp| pp.status.as_deref())
        == Some("not measured")
        && has_verified_note
        && !model.settings.model.trim().is_empty()
    {
        format!(
            "Active brain: {} / {} — verified multimodal vision, reasoning & computer control.",
            model.settings.provider, model.settings.model
        )
    } else {
        picks
            .lines(prov_info.vendor, &model.settings.provider, Some(&model.settings.model))
            .join("  •  ")
    };
    p.draw_text(
        &pick_text,
        FRect::new(c1.x + 14.0, picks_y, c1.w - 28.0, 38.0),
        FontSpec::ui(font::CAPTION, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        true,
    );
    y += c1_h + 14.0;

    y = paint_section_header(p, pal, hits, x, y, w, "API KEYS (WINDOWS CREDENTIAL MANAGER)", None) + 4.0;
    let accts = all_key_accounts();
    let active_acc = provider_by_name(&model.settings.provider).key_account;
    let key_status: Option<(String, _)> = match (model.settings_key_check, model.probing_models) {
        (KeyCheckPhase::Checking, _) => Some(("Checking key...".into(), pal.ink_muted)),
        (KeyCheckPhase::Done(v), true) if v.saves() => {
            Some((format!("{} Auto-detecting best model...", v.message()), pal.ok_text))
        }
        (KeyCheckPhase::Done(v), _) => Some((
            v.message().to_string(),
            if v.saves() { pal.ok_text } else { pal.danger },
        )),
        (KeyCheckPhase::Idle, true) => Some(("Auto-detecting best model...".into(), pal.ink_muted)),
        (KeyCheckPhase::Idle, false) => None,
    };
    let list_top = if key_status.is_some() { 68.0 } else { 52.0 };
    let c2_h = list_top + 10.0 + accts.len() as f32 * 36.0;
    let c2 = FRect::new(x, y, w, c2_h);
    paint_card(p, pal, c2, radius::CARD, false, None);

    // Input row for selected provider's key (or OpenAI default)
    let target_acc = active_acc.unwrap_or("OPENAI_API_KEY");
    let target_prov = active_acc.map(|_| model.settings.provider.as_str()).unwrap_or("OpenAI");
    let kr = FRect::new(c2.x + 14.0, c2.y + 10.0, c2.w - 150.0, 30.0);
    let mut ktf = model.settings_key_field.clone();
    ktf.focused = model.active_field == ActiveField::SettingsApiKey;
    ktf.paint(
        p,
        kr,
        &format!("Paste key for {target_acc}"),
        true,
        pal,
        interaction.caret_visible,
    );
    hits.push("field_set_key", "", kr);
    paint_primary_button(
        p,
        pal,
        hits,
        FRect::new(c2.x + c2.w - 126.0, c2.y + 10.0, 112.0, 30.0),
        if model.settings_key_check == KeyCheckPhase::Checking {
            "Checking..."
        } else {
            "Save key"
        },
        "set_save_key",
        &format!("{target_prov}|{target_acc}"),
        model.settings_key_field.text.trim().is_empty(),
        false,
    );
    if let Some((status_txt, status_col)) = key_status {
        p.draw_text(
            &status_txt,
            FRect::new(c2.x + 14.0, c2.y + 44.0, c2.w - 28.0, 18.0),
            FontSpec::ui(font::CAPTION, FontWeight::Medium),
            status_col,
            TextAlign::Leading,
            true,
            false,
        );
    }
    for (idx, acc) in accts.iter().enumerate() {
        let ry = c2.y + list_top + idx as f32 * 36.0;
        paint_divider(p, pal, c2.x + 14.0, ry, c2.w - 28.0);
        let saved = model.key_is_saved(acc);
        p.draw_text(
            acc,
            FRect::new(c2.x + 14.0, ry, 240.0, 36.0),
            FontSpec::mono(font::MONO_SIZE, FontWeight::Semibold),
            pal.ink,
            TextAlign::Leading,
            true,
            false,
        );
        p.draw_text(
            if saved {
                "Saved in Credential Manager"
            } else {
                "Not set"
            },
            FRect::new(c2.x + 260.0, ry, 220.0, 36.0),
            FontSpec::ui(font::CAPTION, FontWeight::Regular),
            if saved { pal.ok_text } else { pal.ink_subtle },
            TextAlign::Leading,
            true,
            false,
        );
        if saved {
            paint_link_button(
                p,
                pal,
                hits,
                FRect::new(c2.x + c2.w - 72.0, ry + 6.0, 58.0, 24.0),
                "Remove",
                "set_del_key",
                acc,
                false,
            );
        }
    }
    y + c2_h + 12.0
}

fn paint_safety_tab(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    y = paint_section_header(p, pal, hits, x, y, w, "CONFIRMATIONS & MODE", None) + 4.0;
    let c1 = FRect::new(x, y, w, 174.0);
    paint_card(p, pal, c1, radius::CARD, false, None);

    p.draw_text(
        "Ask before sends, deletes, purchases, payments and passwords",
        FRect::new(c1.x + 14.0, c1.y + 10.0, c1.w - 76.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c1.x + c1.w - 48.0,
        c1.y + 12.0,
        model.settings.confirm_risky,
        "set_toggle_confirm_risky",
        "",
        false,
    );
    paint_divider(p, pal, c1.x + 14.0, c1.y + 42.0, c1.w - 28.0);

    p.draw_text(
        "Confirmation countdown",
        FRect::new(c1.x + 14.0, c1.y + 52.0, 220.0, 24.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    let cd_str = model.settings.countdown.to_string();
    paint_segmented(
        p,
        pal,
        hits,
        FRect::new(c1.x + c1.w - 194.0, c1.y + 50.0, 180.0, 26.0),
        &[("1", "1 s", true), ("3", "3 s", true), ("5", "5 s", true)],
        &cd_str,
        "set_countdown",
    );
    paint_divider(p, pal, c1.x + 14.0, c1.y + 86.0, c1.w - 28.0);

    p.draw_text(
        "Allow unattended Drive mode (acts without pausing for each action)",
        FRect::new(c1.x + 14.0, c1.y + 96.0, c1.w - 76.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c1.x + c1.w - 48.0,
        c1.y + 98.0,
        model.settings.drive_consent,
        "set_toggle_drive_consent",
        "",
        false,
    );
    p.draw_text(
        "Esc twice stops any running task immediately. ConfirmPill hover pauses the countdown and forbids Enter/Space.",
        FRect::new(c1.x + 14.0, c1.y + 130.0, c1.w - 28.0, 32.0),
        FontSpec::ui(font::CAPTION, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        true,
    );
    y += 188.0;

    y = paint_section_header(p, pal, hits, x, y, w, "WINDOW ISOLATION", None) + 4.0;
    let c2 = FRect::new(x, y, w, 66.0);
    paint_card(p, pal, c2, radius::CARD, false, None);
    p.draw_text(
        "Let the model see Voxis overlays",
        FRect::new(c2.x + 14.0, c2.y + 10.0, c2.w - 76.0, 20.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    p.draw_text(
        "Off keeps WDA_EXCLUDEFROMCAPTURE enabled so overlays stay invisible to screen capture.",
        FRect::new(c2.x + 14.0, c2.y + 32.0, c2.w - 76.0, 20.0),
        FontSpec::ui(font::CAPTION, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c2.x + c2.w - 48.0,
        c2.y + 20.0,
        model.settings.let_model_see_voxis,
        "set_toggle_see_voxis",
        "",
        false,
    );
    y + 78.0
}

fn paint_shortcuts_tab(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    y = paint_section_header(
        p,
        pal,
        hits,
        x,
        y,
        w,
        "GLOBAL SHORTCUTS",
        Some(("Restore defaults", "set_reset_shortcuts", "")),
    ) + 4.0;
    let card = FRect::new(x, y, w, 152.0);
    paint_card(p, pal, card, radius::CARD, false, None);

    let rows = [
        (
            0usize,
            "Hold to talk (Push-to-Talk)",
            model.settings.companion.talk.as_str(),
        ),
        (
            1usize,
            "Open Command Box",
            model.settings.companion.open.as_deref().unwrap_or("none"),
        ),
        (
            2usize,
            "Stop running task (+ Esc twice)",
            model.settings.companion.stop.as_deref().unwrap_or("none"),
        ),
    ];
    for (idx, lbl, spec) in rows {
        let ry = card.y + idx as f32 * 50.0;
        if idx > 0 {
            paint_divider(p, pal, card.x + 14.0, ry, card.w - 28.0);
        }
        p.draw_text(
            lbl,
            FRect::new(card.x + 14.0, ry + 13.0, 260.0, 24.0),
            FontSpec::ui(font::BODY, FontWeight::Medium),
            pal.ink,
            TextAlign::Leading,
            true,
            false,
        );
        let disp = CompanionSettings::display_shortcut(spec);
        let is_rec = model.recording_shortcut == Some(idx);
        let btn_lbl = if is_rec {
            "Press keys... (Esc cancels)"
        } else {
            disp.as_str()
        };
        paint_secondary_button(
            p,
            pal,
            hits,
            FRect::new(card.x + card.w - 204.0, ry + 11.0, 190.0, 28.0),
            btn_lbl,
            None,
            "set_record_shortcut",
            &idx.to_string(),
            false,
            is_rec,
        );
    }
    y += 162.0;

    if let Some(err) = &model.shortcut_error {
        p.draw_text(
            err,
            FRect::new(x, y, w, 24.0),
            FontSpec::ui(font::CALLOUT, FontWeight::Medium),
            pal.danger,
            TextAlign::Leading,
            true,
            false,
        );
        y += 28.0;
    }

    let kw = paint_keycap(p, pal, x, y + 2.0, "Esc x2", true);
    p.draw_text(
        "Esc twice always cancels an active run or confirmation, regardless of custom shortcuts.",
        FRect::new(x + kw + 10.0, y, w - kw - 10.0, 22.0),
        FontSpec::ui(font::CAPTION, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    y + 32.0
}

fn paint_privacy_tab(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
    interaction: &InteractionState,
    anchor: &mut Option<(&'static str, FRect)>,
) -> f32 {
    y = paint_section_header(p, pal, hits, x, y, w, "WHAT LEAVES THIS PC", None) + 4.0;
    let c1 = FRect::new(x, y, w, 108.0);
    paint_card(p, pal, c1, radius::CARD, false, None);
    p.draw_text(
        &model.sending_text(),
        FRect::new(c1.x + 14.0, c1.y + 10.0, c1.w - 28.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Semibold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_segmented(
        p,
        pal,
        hits,
        FRect::new(c1.x + 14.0, c1.y + 38.0, 280.0, 26.0),
        &[("screen", "Whole screen", true), ("app", "Private mode: one app", true)],
        model.settings.capture_mode.as_str(),
        "set_capture_mode",
    );
    if model.settings.capture_mode == CaptureMode::App {
        let ar = FRect::new(c1.x + 306.0, c1.y + 36.0, c1.w - 320.0, 30.0);
        let lbl = if model.settings.private_app.is_empty() {
            "Pick an app"
        } else {
            &model.settings.private_app
        };
        paint_picker_pill(
            p,
            pal,
            hits,
            ar,
            lbl,
            "set_toggle_app_dd",
            "",
            model.settings.private_app.is_empty(),
        );
        if model.dropdown_open == Some("set_app_dd") {
            *anchor = Some(("set_app_dd", ar));
        }
    }
    p.draw_text(
        Disclosure::PRIVATE_MODE_HINT,
        FRect::new(c1.x + 14.0, c1.y + 74.0, c1.w - 28.0, 22.0),
        FontSpec::ui(font::CAPTION, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    y += 120.0;

    y = paint_section_header(p, pal, hits, x, y, w, "PERMISSIONS & LOCAL MEMORY", None) + 4.0;
    let c2 = FRect::new(x, y, w, 128.0);
    paint_card(p, pal, c2, radius::CARD, false, None);
    let r = model.readiness.as_ref();
    let mic_txt = match r.map(|s| s.microphone) {
        Some(MicConsent::Allowed) => "Allowed",
        Some(MicConsent::Denied) => "Denied",
        Some(MicConsent::Restricted) => "Restricted",
        _ => "Prompt on use",
    };
    let cap_txt = if r.is_none_or(|s| s.capture_available) {
        "Ready"
    } else {
        "Unavailable"
    };
    p.draw_text(
        &format!("Screen capture: {cap_txt}   •   Microphone: {mic_txt}"),
        FRect::new(c2.x + 14.0, c2.y + 10.0, c2.w - 190.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(c2.x + c2.w - 166.0, c2.y + 8.0, 152.0, 26.0),
        "Open Mic Settings",
        None,
        "set_open_mic_win",
        "",
        false,
        false,
    );
    paint_divider(p, pal, c2.x + 14.0, c2.y + 42.0, c2.w - 28.0);

    p.draw_text(
        &format!(
            "Remember recent tasks & preferences ({} tasks, {} prefs kept locally)",
            model.memory.contents.tasks.len(),
            model.memory.contents.preferences.len(),
        ),
        FRect::new(c2.x + 14.0, c2.y + 52.0, c2.w - 150.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        c2.x + c2.w - 48.0,
        c2.y + 54.0,
        model.settings.companion.memory_enabled,
        "set_toggle_memory",
        "",
        false,
    );
    paint_divider(p, pal, c2.x + 14.0, c2.y + 84.0, c2.w - 28.0);
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(c2.x + 14.0, c2.y + 92.0, 118.0, 26.0),
        "Clear memory",
        None,
        "set_clear_memory",
        "",
        false,
        false,
    );
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(c2.x + 142.0, c2.y + 92.0, 128.0, 26.0),
        "Clear history",
        None,
        "set_clear_history",
        "",
        false,
        false,
    );
    y += 140.0;

    y = paint_section_header(p, pal, hits, x, y, w, "NOTES FOR ONE APP", None) + 4.0;
    let notes_h = 62.0 + (model.app_notes.len().min(4) as f32 * 32.0);
    let c3 = FRect::new(x, y, w, notes_h);
    paint_card(p, pal, c3, radius::CARD, false, None);
    let app_f = FRect::new(c3.x + 14.0, c3.y + 10.0, 140.0, 30.0);
    let mut atf = model.notes_app_field.clone();
    atf.focused = model.active_field == ActiveField::SettingsAppNotesApp;
    atf.paint(p, app_f, "App (e.g. Edge)", false, pal, interaction.caret_visible);
    hits.push("field_set_note_app", "", app_f);

    let txt_f = FRect::new(c3.x + 162.0, c3.y + 10.0, c3.w - 266.0, 30.0);
    let mut ntf = model.notes_text_field.clone();
    ntf.focused = model.active_field == ActiveField::SettingsAppNotesText;
    ntf.paint(
        p,
        txt_f,
        "One line note for this app",
        false,
        pal,
        interaction.caret_visible,
    );
    hits.push("field_set_note_text", "", txt_f);
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(c3.x + c3.w - 96.0, c3.y + 10.0, 82.0, 30.0),
        "Add note",
        None,
        "set_add_note",
        "",
        false,
        false,
    );

    for (idx, (app, note)) in model.app_notes.iter().take(4).enumerate() {
        let ry = c3.y + 52.0 + idx as f32 * 32.0;
        paint_divider(p, pal, c3.x + 14.0, ry, c3.w - 28.0);
        p.draw_text(
            &format!("{app}: {note}"),
            FRect::new(c3.x + 14.0, ry, c3.w - 94.0, 32.0),
            FontSpec::ui(font::CALLOUT, FontWeight::Regular),
            pal.ink,
            TextAlign::Leading,
            true,
            false,
        );
        paint_link_button(
            p,
            pal,
            hits,
            FRect::new(c3.x + c3.w - 72.0, ry + 5.0, 58.0, 22.0),
            "Remove",
            "set_remove_note",
            app,
            false,
        );
    }
    y + notes_h + 12.0
}

fn paint_about_tab(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    let hero = FRect::new(x, y, w, 86.0);
    paint_card(p, pal, hero, radius::CARD, false, None);
    p.draw_drop_mark(hero.x + 16.0, hero.y + 18.0, 48.0, BuddyState::Idle, pal, 0.9);
    p.draw_text(
        "Voxis for Windows",
        FRect::new(hero.x + 76.0, hero.y + 16.0, 280.0, 24.0),
        FontSpec::ui(font::TITLE, FontWeight::Semibold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    p.draw_text(
        &format!("Version {APP_VERSION}  •  Direct2D / Windows.Graphics.Capture"),
        FRect::new(hero.x + 76.0, hero.y + 42.0, 380.0, 20.0),
        FontSpec::ui(font::CALLOUT, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    y += 100.0;

    y = paint_section_header(p, pal, hits, x, y, w, "UPDATES", None) + 4.0;
    let c1 = FRect::new(x, y, w, 50.0);
    paint_card(p, pal, c1, radius::CARD, false, None);
    p.draw_text(
        &model.update.status_line,
        FRect::new(c1.x + 14.0, c1.y + 13.0, c1.w - 220.0, 24.0),
        FontSpec::ui(font::BODY, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(c1.x + c1.w - 166.0, c1.y + 11.0, 152.0, 28.0),
        &model.update.menu_title,
        Some(IconKind::Refresh),
        "set_check_updates",
        "",
        model.update.checking,
        false,
    );
    y += 64.0;

    y = paint_section_header(p, pal, hits, x, y, w, "SOMETHING NOT WORKING?", None) + 4.0;
    let c2 = FRect::new(x, y, w, 92.0);
    paint_card(p, pal, c2, radius::CARD, false, None);
    p.draw_text(
        DiagnosticReport::CONTENTS_NOTE,
        FRect::new(c2.x + 14.0, c2.y + 10.0, c2.w - 28.0, 38.0),
        FontSpec::ui(font::CAPTION, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        false,
        true,
    );
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(c2.x + 14.0, c2.y + 52.0, 134.0, 28.0),
        "Copy a report",
        Some(IconKind::Bug),
        "set_copy_report",
        "",
        false,
        false,
    );
    if let Some(note) = &model.settings_report_note {
        p.draw_text(
            note,
            FRect::new(c2.x + 158.0, c2.y + 55.0, 220.0, 22.0),
            FontSpec::ui(font::CALLOUT, FontWeight::Regular),
            pal.ok_text,
            TextAlign::Leading,
            true,
            false,
        );
    }
    y + 104.0
}

pub fn handle_settings_event(model: &mut AppModel, ev: &ViewEvent) -> bool {
    match ev {
        ViewEvent::Click { id, arg, .. } => {
            model.active_field = match *id {
                "field_set_brain" => ActiveField::SettingsBrainUrl,
                "field_set_model" => ActiveField::SettingsModel,
                "field_set_key" => ActiveField::SettingsApiKey,
                "field_set_note_app" => ActiveField::SettingsAppNotesApp,
                "field_set_note_text" => ActiveField::SettingsAppNotesText,
                _ => ActiveField::None,
            };
            model.settings_brain_field.focused = model.active_field == ActiveField::SettingsBrainUrl;
            model.settings_model_field.focused = model.active_field == ActiveField::SettingsModel;
            model.settings_key_field.focused = model.active_field == ActiveField::SettingsApiKey;
            model.notes_app_field.focused = model.active_field == ActiveField::SettingsAppNotesApp;
            model.notes_text_field.focused = model.active_field == ActiveField::SettingsAppNotesText;
            if !id.starts_with("set_toggle_") && !id.starts_with("set_pick_") {
                model.dropdown_open = None;
            }
            match *id {
                "field_set_brain"
                | "field_set_model"
                | "field_set_key"
                | "field_set_note_app"
                | "field_set_note_text" => {}
                "set_tab" => {
                    model.settings_tab = SettingsTab::ALL
                        .iter()
                        .copied()
                        .find(|t| t.label() == arg)
                        .unwrap_or(SettingsTab::General);
                    model.dropdown_open = None;
                    model.recording_shortcut = None;
                }
                "set_cursor_speed" => {
                    model.settings.cursor_speed = CursorSpeed::parse(arg);
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_toggle_buddy" => {
                    model.settings.show_buddy = !model.settings.show_buddy;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_toggle_follow" => {
                    model.settings.follow_cursor = !model.settings.follow_cursor;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_toggle_drawing" => {
                    model.settings.drawing_on = !model.settings.drawing_on;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_toggle_drawings_vis" => {
                    let next = !model.settings.drawings_visible;
                    model.push_cmd(UiCommand::SetDrawingsVisible(next));
                }
                "set_toggle_login" => model.push_cmd(UiCommand::SetLaunchAtLogin(!model.launch_at_login)),
                "set_toggle_update_daily" => {
                    model.settings.update_daily = !model.settings.update_daily;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_run_onboarding" => model.push_cmd(UiCommand::RunOnboarding),
                "set_toggle_mic_dd" => {
                    model.dropdown_open = if model.dropdown_open == Some("set_mic_dd") {
                        None
                    } else {
                        Some("set_mic_dd")
                    };
                }
                "set_pick_mic" => {
                    model.settings.companion.microphone_uid = if arg.is_empty() { None } else { Some(arg.clone()) };
                    model.dropdown_open = None;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_refresh_audio" => model.push_cmd(UiCommand::RefreshAudioAndVoices),
                "set_toggle_voice_local" => {
                    model.settings.voice_local = !model.settings.voice_local;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_install_speech" => model.push_cmd(UiCommand::InstallSpeechModel(arg.clone())),
                "set_remove_speech" => model.push_cmd(UiCommand::RemoveSpeechModel(arg.clone())),
                "set_cancel_speech" => model.push_cmd(UiCommand::CancelSpeechInstall),
                "set_select_speech" => model.push_cmd(UiCommand::SelectSpeechModel(arg.clone())),
                "set_toggle_voice_on" => {
                    model.settings.voice_on = !model.settings.voice_on;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_voice_engine" => {
                    model.settings.voice_engine = VoiceEngine::parse(arg);
                    model.settings.voice_name.clear();
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_toggle_voice_dd" => {
                    model.dropdown_open = if model.dropdown_open == Some("set_voice_dd") {
                        None
                    } else {
                        Some("set_voice_dd")
                    };
                }
                "set_pick_voice" => {
                    model.settings.voice_name = arg.clone();
                    model.dropdown_open = None;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_voice_rate" => {
                    model.settings.voice_rate = match arg.as_str() {
                        "slow" => 0.25,
                        "fast" => 0.8,
                        _ => 0.5,
                    };
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_play_test_reply" => model.push_cmd(UiCommand::PlayTestReply),
                "set_connect_brain" => {
                    model.settings.brain_url = model.settings_brain_field.text.trim().to_string();
                    model.push_cmd(UiCommand::SaveSettings);
                    model.push_cmd(UiCommand::ConnectBrain);
                }
                "set_toggle_autostart" => {
                    model.settings.auto_start_brain = !model.settings.auto_start_brain;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_toggle_provider_dd" => {
                    model.dropdown_open = if model.dropdown_open == Some("set_provider_dd") {
                        None
                    } else {
                        Some("set_provider_dd")
                    };
                }
                "set_pick_provider" => {
                    model.dropdown_open = None;
                    model.push_cmd(UiCommand::ChooseProvider(arg.clone()));
                }
                "set_toggle_model_dd" => {
                    model.dropdown_open = if model.dropdown_open == Some("set_model_dd") {
                        None
                    } else {
                        Some("set_model_dd")
                    };
                }
                "set_pick_model" => {
                    model.dropdown_open = None;
                    model.push_cmd(UiCommand::SelectDetectedModel(arg.clone()));
                }
                "set_auto_detect_model" => {
                    model.dropdown_open = None;
                    model.push_cmd(UiCommand::AutoDetectModels);
                }
                "set_save_key" => {
                    if let Some((prov, acc)) = arg.split_once('|') {
                        let v = model.settings_key_field.text.trim().to_string();
                        model.settings_key_check = KeyCheckPhase::Checking;
                        model.push_cmd(UiCommand::CheckAndSaveKey {
                            account: acc.to_string(),
                            provider: prov.to_string(),
                            value: v,
                        });
                    }
                }
                "set_del_key" => model.push_cmd(UiCommand::DeleteKey(arg.clone())),
                "set_toggle_confirm_risky" => {
                    model.settings.confirm_risky = !model.settings.confirm_risky;
                    model.push_cmd(UiCommand::SaveSettings);
                    model.push_cmd(UiCommand::ConnectBrain);
                }
                "set_countdown" => {
                    model.settings.countdown = arg.parse().unwrap_or(3);
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_toggle_drive_consent" => {
                    model.settings.drive_consent = !model.settings.drive_consent;
                    model.push_cmd(UiCommand::SaveSettings);
                    model.push_cmd(UiCommand::ConnectBrain);
                }
                "set_toggle_see_voxis" => {
                    model.settings.let_model_see_voxis = !model.settings.let_model_see_voxis;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_record_shortcut" => {
                    model.recording_shortcut = arg.parse().ok();
                    model.shortcut_error = None;
                }
                "set_reset_shortcuts" => {
                    model.recording_shortcut = None;
                    model.shortcut_error = None;
                    model.push_cmd(UiCommand::ResetShortcuts);
                }
                "set_capture_mode" => model.push_cmd(UiCommand::SetCaptureMode(CaptureMode::parse(arg))),
                "set_toggle_app_dd" => {
                    model.dropdown_open = if model.dropdown_open == Some("set_app_dd") {
                        None
                    } else {
                        Some("set_app_dd")
                    };
                }
                "set_pick_private_app" => {
                    model.dropdown_open = None;
                    model.push_cmd(UiCommand::SetPrivateApp(arg.clone()));
                }
                "set_open_mic_win" => model.push_cmd(UiCommand::OpenWindowsSettings("ms-settings:privacy-microphone")),
                "set_toggle_memory" => {
                    model.settings.companion.memory_enabled = !model.settings.companion.memory_enabled;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "set_clear_memory" => model.push_cmd(UiCommand::ClearMemory),
                "set_clear_history" => model.push_cmd(UiCommand::ClearHistory),
                "set_add_note" => {
                    let app = model.notes_app_field.text.trim().to_string();
                    let note = model.notes_text_field.text.trim().to_string();
                    if !app.is_empty() && !note.is_empty() {
                        model.notes_text_field.set_text("");
                        model.push_cmd(UiCommand::AddAppNote { app, note });
                    }
                }
                "set_remove_note" => model.push_cmd(UiCommand::RemoveAppNotes { app: arg.clone() }),
                "set_check_updates" => {
                    if model.update.latest_version.is_some() && model.update.staged_path.is_none() {
                        model.push_cmd(UiCommand::DownloadAndStageUpdate);
                    } else {
                        model.push_cmd(UiCommand::CheckForUpdates);
                    }
                }
                "set_copy_report" => model.push_cmd(UiCommand::CopyDiagnosticReport),
                _ => return false,
            }
            true
        }
        ViewEvent::KeyDown { vk, ctrl, shift, alt } => {
            if let Some(slot) = model.recording_shortcut {
                if *vk == 0x1B {
                    model.recording_shortcut = None;
                    return true;
                }
                if let Some(spec) = format_vk_shortcut(*vk, *ctrl, *shift, *alt, false) {
                    let talk = model.settings.companion.talk.clone();
                    let open = model.settings.companion.open.clone().unwrap_or_default();
                    let stop = model.settings.companion.stop.clone().unwrap_or_default();
                    let others: Vec<&str> = match slot {
                        0 => vec![open.as_str(), stop.as_str()],
                        1 => vec![talk.as_str(), stop.as_str()],
                        _ => vec![talk.as_str(), open.as_str()],
                    };
                    match CompanionSettings::validate_shortcut(&spec, &others) {
                        Ok(_) => {
                            match slot {
                                0 => model.settings.companion.talk = spec,
                                1 => model.settings.companion.open = Some(spec),
                                _ => model.settings.companion.stop = Some(spec),
                            }
                            model.recording_shortcut = None;
                            model.shortcut_error = None;
                            model.push_cmd(UiCommand::SaveSettings);
                            model.push_cmd(UiCommand::ApplyHotkeyBindings);
                        }
                        Err(e) => {
                            model.shortcut_error = Some(e);
                        }
                    }
                }
                return true;
            }
            if *vk == 0x0D {
                if model.active_field == ActiveField::SettingsModel {
                    model.settings.model = model.settings_model_field.text.trim().to_string();
                    model.push_cmd(UiCommand::SaveSettings);
                    return true;
                }
                if model.active_field == ActiveField::SettingsBrainUrl {
                    model.settings.brain_url = model.settings_brain_field.text.trim().to_string();
                    model.push_cmd(UiCommand::SaveSettings);
                    model.push_cmd(UiCommand::ConnectBrain);
                    return true;
                }
            }
            if let Some(tf) = model.active_field_mut() {
                return handle_text_key(tf, *vk, *ctrl);
            }
            false
        }
        ViewEvent::Char { ch } => {
            if model.recording_shortcut.is_some() {
                return false;
            }
            if let Some(tf) = model.active_field_mut() {
                let changed = handle_text_char(tf, *ch);
                if changed && model.active_field == ActiveField::SettingsModel {
                    model.settings.model = model.settings_model_field.text.trim().to_string();
                }
                return changed;
            }
            false
        }
        ViewEvent::Closed => {
            model.settings_open = false;
            model.recording_shortcut = None;
            model.dropdown_open = None;
            model.push_cmd(UiCommand::SaveSettings);
            true
        }
        ViewEvent::LostFocus => false,
    }
}

pub fn render_settings_surface(
    engine: &D2DEngine,
    model: &AppModel,
    pal: &Palette,
    scale: f32,
) -> Result<RenderSurface, String> {
    let mut hits = HitMap::default();
    let mut inter = InteractionState::default();
    render_offscreen(engine, SETTINGS_WIDTH, SETTINGS_HEIGHT, scale, |p| {
        paint_settings(p, pal, &mut hits, model, SETTINGS_WIDTH, SETTINGS_HEIGHT, &mut inter);
    })
}
