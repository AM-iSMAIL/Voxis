//! 5-step Onboarding wizard (`720x700`) and standalone Disclosure consent window
//! (`480x270`), matching `Onboarding*.swift` and `ShareView.swift`.

use voxis_client_core::protocol::Mode;

use super::controls::{
    InteractionState, ViewEvent, handle_text_char, handle_text_key, paint_card, paint_divider, paint_dropdown_menu,
    paint_keycap, paint_link_button, paint_picker_pill, paint_primary_button, paint_scrollbar, paint_secondary_button,
    paint_segmented, paint_switch, render_offscreen,
};
use super::model::{ActiveField, AppModel, DemoPhase, FirstLookPhase, KeyCheckPhase, UiCommand};
use super::render::{D2DEngine, FRect, FontSpec, FontWeight, HitMap, IconKind, Painter, RenderSurface, TextAlign};
use super::store::{
    AgentCli, CaptureMode, CompanionSettings, Disclosure, LOCAL_SPEECH_MODELS, ModelPicks, OnboardingStep,
    SpeechModelState, VoiceEngine, provider_by_name,
};
use super::theme::{BuddyState, Palette, Rgba, font, radius};
use crate::readiness_core::MicConsent;

pub const ONBOARDING_WIDTH: f32 = 720.0;
pub const ONBOARDING_HEIGHT: f32 = 700.0;
pub const DISCLOSURE_WIDTH: f32 = 480.0;
pub const DISCLOSURE_HEIGHT: f32 = 270.0;

const MANUAL_PROVIDERS: [(&str, &str); 6] = [
    ("OpenAI", "OpenAI"),
    ("Anthropic", "Anthropic"),
    ("Gemini", "Gemini"),
    ("OpenRouter", "OpenRouter"),
    ("DeepSeek", "DeepSeek"),
    ("Local", "Ollama"),
];

pub fn paint_onboarding(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    w: f32,
    h: f32,
    interaction: &mut InteractionState,
) {
    p.fill_rect(FRect::new(0.0, 0.0, w, h), pal.canvas);

    // 1. Sky gradient hero band
    let hero_h = 152.0;
    let sky_stops = [
        (0.0, pal.sky_stops[0]),
        (0.35, pal.sky_stops[1]),
        (0.7, pal.sky_stops[2]),
        (1.0, pal.sky_stops[3]),
    ];
    p.fill_gradient_rect(FRect::new(0.0, 0.0, w, hero_h), 0.0, &sky_stops, true);

    // Step indicator pills along top of sky hero
    let steps = [
        (OnboardingStep::Agent, "1", "Agent"),
        (OnboardingStep::Share, "2", "Share"),
        (OnboardingStep::Permissions, "3", "Permissions"),
        (OnboardingStep::Voice, "4", "Voice"),
        (OnboardingStep::Practice, "5", "Practice"),
    ];
    let mut sx = 32.0;
    let facts = model.onboarding_facts();
    for (step, num, lbl) in steps {
        let active = model.onboarding.step == step;
        let passed = (step as usize) < (model.onboarding.step as usize);
        let pill_w = (lbl.chars().count() as f32 * 6.8 + 38.0).max(74.0);
        let pr = FRect::new(sx, 18.0, pill_w, 24.0);
        p.fill_rounded_rect(
            pr,
            12.0,
            if active {
                pal.surface
            } else {
                pal.surface.with_alpha(0.55)
            },
        );
        if active {
            p.stroke_rounded_rect(pr, 12.0, pal.accent, 1.2);
        }
        p.fill_circle(
            pr.x + 12.0,
            pr.y + 12.0,
            7.5,
            if active || passed { pal.accent } else { pal.ink_subtle },
        );
        p.draw_text(
            num,
            FRect::new(pr.x + 4.5, pr.y + 4.5, 15.0, 15.0),
            FontSpec::ui(10.0, FontWeight::Bold),
            Rgba::hex(0xFFFFFF),
            TextAlign::Center,
            true,
            false,
        );
        p.draw_text(
            lbl,
            FRect::new(pr.x + 24.0, pr.y, pr.w - 28.0, pr.h),
            FontSpec::ui(
                font::CAPTION,
                if active {
                    FontWeight::Semibold
                } else {
                    FontWeight::Medium
                },
            ),
            if active { pal.ink } else { pal.ink_muted },
            TextAlign::Leading,
            true,
            false,
        );
        if model.onboarding.can_enter(step, facts) {
            hits.push("ob_jump_step", step.key(), pr);
        }
        sx += pill_w + 8.0;
    }

    // Hero title + subtitle + animated Drop mark
    let (title, subtitle) = step_heading(model.onboarding.step);
    p.draw_drop_mark(
        w - 92.0,
        52.0,
        56.0,
        if model.guide.running() {
            BuddyState::Working
        } else {
            BuddyState::Idle
        },
        pal,
        0.9,
    );
    p.draw_text(
        title,
        FRect::new(32.0, 56.0, w - 144.0, 36.0),
        FontSpec::ui(font::OB_TITLE, FontWeight::Bold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    p.draw_text(
        subtitle,
        FRect::new(32.0, 96.0, w - 144.0, 44.0),
        FontSpec::ui(14.5, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        false,
        true,
    );

    // 2. Scrollable content area
    let body_top = hero_h + 14.0;
    let footer_h = 62.0;
    let view_h = h - footer_h - body_top;
    let mut y = body_top - interaction.scroll_y;
    let pad = 32.0;
    let cw = w - pad * 2.0;

    let app_dropdown_anchor: Option<FRect> = match model.onboarding.step {
        OnboardingStep::Agent => {
            y = paint_agent_step(p, pal, hits, model, pad, y, cw, interaction);
            None
        }
        OnboardingStep::Share => paint_share_step(p, pal, hits, model, pad, y, cw, &mut y),
        OnboardingStep::Permissions => {
            y = paint_permissions_step(p, pal, hits, model, pad, y, cw);
            None
        }
        OnboardingStep::Voice => {
            y = paint_voice_step(p, pal, hits, model, pad, y, cw, interaction);
            None
        }
        OnboardingStep::Practice => {
            y = paint_practice_step(p, pal, hits, model, pad, y, cw, interaction);
            None
        }
    };

    if let Some(anchor) = app_dropdown_anchor
        && model.dropdown_open == Some("ob_private_app")
    {
        let items: Vec<(&str, &str)> = model.app_choices.iter().map(|s| (s.as_str(), s.as_str())).collect();
        paint_dropdown_menu(
            p,
            pal,
            hits,
            anchor,
            &items,
            &model.settings.private_app,
            "ob_pick_private_app",
        );
    }

    interaction.content_h = y + interaction.scroll_y + 18.0;
    paint_scrollbar(
        p,
        pal,
        w - 8.0,
        body_top,
        view_h,
        interaction.scroll_y,
        (interaction.content_h - body_top).max(view_h),
    );

    // 3. Pinned footer (Back / Skip / Continue)
    let fy = h - footer_h;
    p.fill_rect(FRect::new(0.0, fy, w, footer_h), pal.surface);
    paint_divider(p, pal, 0.0, fy, w);

    if let Some(note) = footer_note(model) {
        p.draw_text(
            note,
            FRect::new(pad, fy + 18.0, 290.0, 26.0),
            FontSpec::ui(font::CALLOUT, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );
    }
    if model.onboarding.can_go_back() {
        paint_secondary_button(
            p,
            pal,
            hits,
            FRect::new(w - pad - 300.0, fy + 16.0, 82.0, 32.0),
            "Back",
            Some(IconKind::ChevronLeft),
            "ob_back",
            "",
            false,
            interaction.hover_id.as_deref() == Some("ob_back:"),
        );
    }
    if model.onboarding.can_skip() {
        paint_link_button(
            p,
            pal,
            hits,
            FRect::new(w - pad - 208.0, fy + 16.0, 68.0, 32.0),
            "Skip",
            "ob_skip",
            "",
            false,
        );
    }
    let can_next = model.onboarding.can_continue(facts);
    let next_lbl = if model.onboarding.step == OnboardingStep::Practice {
        "Finish"
    } else {
        "Continue"
    };
    paint_primary_button(
        p,
        pal,
        hits,
        FRect::new(w - pad - 130.0, fy + 16.0, 130.0, 32.0),
        next_lbl,
        "ob_next",
        "",
        !can_next,
        interaction.hover_id.as_deref() == Some("ob_next:"),
    );
}

fn step_heading(step: OnboardingStep) -> (&'static str, &'static str) {
    match step {
        OnboardingStep::Agent => (
            "Choose a model",
            "Start with a signed-in AI subscription, paste a key into Windows Credential Manager, or use the safe Demo.",
        ),
        OnboardingStep::Share => (
            "Before anything is sent",
            "Voxis shows the exact services that receive your screen or voice before it connects.",
        ),
        OnboardingStep::Permissions => (
            "Windows readiness",
            "Check screen capture, microphone privacy, and input hooks so Voxis can see and act safely.",
        ),
        OnboardingStep::Voice => (
            "Hold to talk",
            "Speak from any app with a push-to-talk key, optionally transcribe offline on your PC.",
        ),
        OnboardingStep::Practice => (
            "Try it on your terms",
            "Watch a safe practice run first, then choose how much help Voxis provides.",
        ),
    }
}

fn footer_note(model: &AppModel) -> Option<&'static str> {
    match model.onboarding.step {
        OnboardingStep::Share if !model.disclosure_accepted() => Some("Accept the disclosure above to continue."),
        OnboardingStep::Agent
            if !model.has_provider_key() && model.settings.provider != "Demo" && model.settings.provider != "Local" =>
        {
            Some("Check and save your API key, or choose the Demo model below.")
        }
        _ => None,
    }
}

fn paint_agent_step(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
    interaction: &InteractionState,
) -> f32 {
    // First Look instant dry-run CTA
    if model.first_look_available || model.first_look != FirstLookPhase::Idle {
        let fl_label = if model.first_look == FirstLookPhase::Idle {
            "See it work first: try \"scroll down\""
        } else {
            "Try \"scroll down\" again"
        };
        paint_link_button(
            p,
            pal,
            hits,
            FRect::new(x, y, 224.0, 24.0),
            fl_label,
            "ob_first_look",
            "",
            true,
        );
        let status_txt = match &model.first_look {
            FirstLookPhase::Idle => "Instant dry run with no key or capture needed.".to_string(),
            FirstLookPhase::Running => "Running instant dry run...".to_string(),
            FirstLookPhase::Done { ms } => {
                let t = ms.map(|m| format!(" in {m} ms")).unwrap_or_default();
                format!("Done{t}: \"scroll down\" planned locally. Nothing moved.")
            }
            FirstLookPhase::Failed(e) => e.clone(),
        };
        p.draw_text(
            &status_txt,
            FRect::new(x + 232.0, y, w - 232.0, 24.0),
            FontSpec::ui(font::CALLOUT, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );
        y += 34.0;
    }

    // Signed-in agent CLIs
    let any_signed = AgentCli::ALL
        .iter()
        .any(|c| model.agent_accounts.get(c).is_some_and(|a| a.signed_in()));
    if any_signed || !model.agent_accounts.is_empty() {
        p.draw_text(
            "Signed-in subscriptions",
            FRect::new(x, y, w - 120.0, 18.0),
            FontSpec::ui(font::HEADLINE, FontWeight::Semibold),
            pal.ink,
            TextAlign::Leading,
            true,
            false,
        );
        paint_link_button(
            p,
            pal,
            hits,
            FRect::new(x + w - 90.0, y, 90.0, 18.0),
            "Re-check CLIs",
            "ob_probe_agents",
            "",
            false,
        );
        y += 24.0;

        let card_w = (w - 16.0) / 3.0;
        for (idx, cli) in AgentCli::ALL.iter().enumerate() {
            let acc = model
                .agent_accounts
                .get(cli)
                .copied()
                .unwrap_or(super::store::AgentAccount::Missing);
            let cr = FRect::new(x + idx as f32 * (card_w + 8.0), y, card_w, 120.0);
            let (prov, _) = cli.route_provider();
            let active = model.settings.provider == prov;
            paint_card(
                p,
                pal,
                cr,
                radius::CARD,
                false,
                if active { Some(pal.accent) } else { None },
            );
            p.draw_text(
                cli.binary(),
                FRect::new(cr.x + 12.0, cr.y + 10.0, cr.w - 24.0, 20.0),
                FontSpec::ui(font::HEADLINE, FontWeight::Semibold),
                pal.ink,
                TextAlign::Leading,
                true,
                false,
            );
            p.draw_text(
                cli.card_line(),
                FRect::new(cr.x + 12.0, cr.y + 32.0, cr.w - 24.0, 44.0),
                FontSpec::ui(font::CAPTION, FontWeight::Regular),
                if acc.signed_in() { pal.ok_text } else { pal.ink_muted },
                TextAlign::Leading,
                false,
                true,
            );
            let br = FRect::new(cr.x + 12.0, cr.y + 84.0, cr.w - 24.0, 24.0);
            if acc.signed_in() {
                paint_primary_button(
                    p,
                    pal,
                    hits,
                    br,
                    if active { "Selected" } else { cli.button_title() },
                    "ob_pick_provider",
                    prov,
                    active,
                    interaction.hover_id.as_deref() == Some(&format!("ob_pick_provider:{prov}")),
                );
            } else {
                paint_secondary_button(
                    p,
                    pal,
                    hits,
                    br,
                    cli.button_title(),
                    None,
                    "ob_cli_signin",
                    cli.binary(),
                    false,
                    interaction.hover_id.as_deref() == Some(&format!("ob_cli_signin:{}", cli.binary())),
                );
            }
        }
        y += 132.0;
    }

    // Configure manually
    let manual_open = model.manual_open.unwrap_or(!any_signed);
    let mhdr = FRect::new(x, y, 220.0, 24.0);
    p.draw_icon(
        if manual_open {
            IconKind::ChevronDown
        } else {
            IconKind::ChevronRight
        },
        FRect::new(x, y + 6.0, 12.0, 12.0),
        pal.ink_muted,
    );
    p.draw_text(
        "Configure manually (API key or Ollama)",
        FRect::new(x + 18.0, y, 260.0, 24.0),
        FontSpec::ui(font::HEADLINE, FontWeight::Semibold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    hits.push("ob_toggle_manual", "", mhdr);
    y += 28.0;

    if manual_open {
        let card = FRect::new(x, y, w, 148.0);
        paint_card(p, pal, card, radius::CARD, false, None);
        let opts: Vec<(&str, &str, bool)> = MANUAL_PROVIDERS.iter().map(|&(v, l)| (v, l, true)).collect();
        paint_segmented(
            p,
            pal,
            hits,
            FRect::new(card.x + 12.0, card.y + 12.0, card.w - 24.0, 28.0),
            &opts,
            &model.settings.provider,
            "ob_pick_provider",
        );

        let info = provider_by_name(&model.settings.provider);
        let picks = ModelPicks::shared();
        let rec = picks.default_model(info.name, &model.settings.model);
        p.draw_text(
            &format!("Recommended: {}   •   Saved in Windows Credential Manager", rec),
            FRect::new(card.x + 12.0, card.y + 48.0, card.w - 24.0, 18.0),
            FontSpec::ui(font::CAPTION, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );

        if let Some(acc) = info.key_account {
            let saved = model.key_is_saved(acc);
            let krect = FRect::new(card.x + 12.0, card.y + 72.0, card.w - 134.0, 32.0);
            let mut ktf = model.onboarding_key_draft.clone();
            ktf.focused = model.active_field == ActiveField::OnboardingApiKey;
            ktf.paint(
                p,
                krect,
                if saved {
                    "Key saved in Credential Manager (paste to replace)"
                } else {
                    acc
                },
                true,
                pal,
                interaction.caret_visible,
            );
            hits.push("field_ob_key", "", krect);

            paint_primary_button(
                p,
                pal,
                hits,
                FRect::new(card.x + card.w - 114.0, card.y + 72.0, 102.0, 32.0),
                if model.onboarding_key_check == KeyCheckPhase::Checking {
                    "Checking..."
                } else {
                    "Check & save"
                },
                "ob_check_save_key",
                acc,
                model.onboarding_key_draft.text.trim().is_empty(),
                interaction.hover_id.as_deref() == Some(&format!("ob_check_save_key:{acc}")),
            );

            let check_line = match model.onboarding_key_check {
                KeyCheckPhase::Idle => {
                    if saved {
                        format!("{acc} is saved securely on this PC.")
                    } else {
                        format!("Paste your {acc} key and click Check & save.")
                    }
                }
                KeyCheckPhase::Checking => "Checking key against provider endpoint...".into(),
                KeyCheckPhase::Done(v) => v.message().to_string(),
            };
            p.draw_text(
                &check_line,
                FRect::new(card.x + 12.0, card.y + 112.0, card.w - 24.0, 22.0),
                FontSpec::ui(font::CAPTION, FontWeight::Regular),
                match model.onboarding_key_check {
                    KeyCheckPhase::Done(v) if v.saves() => pal.ok_text,
                    KeyCheckPhase::Done(_) => pal.danger,
                    _ if saved => pal.ok_text,
                    _ => pal.ink_muted,
                },
                TextAlign::Leading,
                true,
                false,
            );
        } else {
            p.draw_text(
                "Runs locally via Ollama on this PC. No cloud API key needed.",
                FRect::new(card.x + 12.0, card.y + 82.0, card.w - 24.0, 22.0),
                FontSpec::ui(font::BODY, FontWeight::Regular),
                pal.ok_text,
                TextAlign::Leading,
                true,
                false,
            );
        }
        y += 158.0;
    }

    // Demo card
    let demo_active = model.settings.provider == "Demo";
    let dcard = FRect::new(x, y, w, 58.0);
    paint_card(
        p,
        pal,
        dcard,
        radius::CARD,
        true,
        if demo_active { Some(pal.accent) } else { None },
    );
    p.draw_text(
        "Demo runs on this PC and clicks nothing. It shows a scripted plan so you can explore safely.",
        FRect::new(dcard.x + 12.0, dcard.y + 10.0, dcard.w - 170.0, 38.0),
        FontSpec::ui(font::CALLOUT, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        true,
    );
    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(dcard.x + dcard.w - 148.0, dcard.y + 15.0, 136.0, 28.0),
        if demo_active {
            "Using Demo model"
        } else {
            "Use the Demo model"
        },
        None,
        "ob_use_demo",
        "",
        demo_active,
        interaction.hover_id.as_deref() == Some("ob_use_demo:"),
    );
    y + 68.0
}

fn paint_share_step(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
    out_y: &mut f32,
) -> Option<FRect> {
    let card = FRect::new(x, y, w, 108.0);
    paint_card(p, pal, card, radius::CARD, false, None);
    p.fill_rounded_rect(
        FRect::new(card.x + 2.0, card.y + 14.0, 4.0, card.h - 28.0),
        2.0,
        pal.accent,
    );
    p.draw_text(
        &model.disclosure_text(),
        FRect::new(card.x + 18.0, card.y + 14.0, card.w - 32.0, card.h - 28.0),
        FontSpec::ui(font::HEADLINE, FontWeight::Medium),
        pal.ink,
        TextAlign::Leading,
        true,
        true,
    );
    y += 120.0;

    p.draw_text(
        Disclosure::ON_DEVICE_SPEECH,
        FRect::new(x, y, w, 34.0),
        FontSpec::ui(font::CALLOUT, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        false,
        true,
    );
    y += 42.0;

    p.draw_text(
        "Share",
        FRect::new(x, y + 4.0, 56.0, 22.0),
        FontSpec::ui(font::LABEL, FontWeight::Semibold),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    paint_segmented(
        p,
        pal,
        hits,
        FRect::new(x + 62.0, y, 310.0, 28.0),
        &[("screen", "Whole screen", true), ("app", "Private mode: one app", true)],
        model.settings.capture_mode.as_str(),
        "ob_capture_mode",
    );
    y += 38.0;

    let mut anchor = None;
    if model.settings.capture_mode == CaptureMode::App {
        p.draw_text(
            "App to share",
            FRect::new(x, y + 4.0, 90.0, 22.0),
            FontSpec::ui(font::LABEL, FontWeight::Semibold),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );
        let pr = FRect::new(x + 96.0, y, 240.0, 30.0);
        let lbl = if model.settings.private_app.is_empty() {
            "Pick an app"
        } else {
            &model.settings.private_app
        };
        paint_picker_pill(
            p,
            pal,
            hits,
            pr,
            lbl,
            "ob_toggle_app_dropdown",
            "",
            model.settings.private_app.is_empty(),
        );
        anchor = Some(pr);
        y += 38.0;
        p.draw_text(
            &format!("{}.", model.sending_text()),
            FRect::new(x, y, w, 24.0),
            FontSpec::ui(font::CALLOUT, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );
        y += 30.0;
    } else {
        p.draw_text(
            &format!(
                "{} Turn it on here or later in Settings > Privacy.",
                Disclosure::PRIVATE_MODE_HINT
            ),
            FRect::new(x, y, w, 24.0),
            FontSpec::ui(font::CALLOUT, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );
        y += 32.0;
    }

    let accepted = model.disclosure_accepted();
    let app_missing = model.settings.capture_mode == CaptureMode::App && model.shared_app().is_none();
    if accepted {
        p.fill_circle(x + 9.0, y + 14.0, 8.0, pal.live.with_alpha(0.16));
        p.draw_icon(IconKind::Check, FRect::new(x + 4.0, y + 9.0, 10.0, 10.0), pal.live);
        p.draw_text(
            "Consent recorded for the current recipients.",
            FRect::new(x + 24.0, y + 4.0, w - 24.0, 22.0),
            FontSpec::ui(font::HEADLINE, FontWeight::Semibold),
            pal.ok_text,
            TextAlign::Leading,
            true,
            false,
        );
    } else {
        paint_primary_button(
            p,
            pal,
            hits,
            FRect::new(x, y, 138.0, 32.0),
            "I understand",
            "ob_accept_disclosure",
            "",
            app_missing,
            false,
        );
    }
    *out_y = y + 44.0;
    anchor
}

fn paint_permissions_step(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
) -> f32 {
    let r = model.readiness.as_ref();
    let cap_ok = r.is_none_or(|st| st.capture_available);
    let mic_ok = r.is_none_or(|st| {
        matches!(st.microphone, MicConsent::Allowed | MicConsent::NotAsked) && !st.mic_devices.is_empty()
    });
    let elevated = r.is_some_and(|st| st.is_elevated);
    let rows = [
        (
            IconKind::Keyboard,
            "Control & Input Hooks",
            "Press buttons and type for you. Stops the moment you touch the mouse.",
            true,
            if elevated {
                "Running elevated: can also drive administrator windows."
            } else {
                "Standard user: elevated administrator windows remain protected by Windows UIPI."
            },
            None::<(&str, &str)>,
        ),
        (
            IconKind::Eye,
            "Screen Capture (Windows.Graphics.Capture)",
            "See the screen or your chosen app so Voxis knows where to point.",
            cap_ok,
            if cap_ok {
                "Windows Graphics Capture ready."
            } else {
                "Graphics capture unavailable in this session."
            },
            None,
        ),
        (
            IconKind::Mic,
            "Microphone",
            "Hear you while you hold the push-to-talk keys.",
            mic_ok,
            match r.map(|s| s.microphone) {
                Some(MicConsent::Denied) => {
                    "Turn on microphone access in Windows Settings > Privacy & Security > Microphone."
                }
                Some(MicConsent::Restricted) => "Group policy restricts microphone access on this PC.",
                _ if r.is_some_and(|s| s.mic_devices.is_empty()) => {
                    "No active microphone detected. You can still type requests."
                }
                _ => "Ready for WASAPI microphone capture.",
            },
            Some(("Open Windows Settings", "ms-settings:privacy-microphone")),
        ),
    ];

    for (ic, title, why, ok, detail, link) in rows {
        let cr = FRect::new(x, y, w, 78.0);
        paint_card(
            p,
            pal,
            cr,
            radius::CARD,
            false,
            if ok { None } else { Some(pal.accent) },
        );
        p.draw_icon(ic, FRect::new(cr.x + 14.0, cr.y + 18.0, 16.0, 16.0), pal.ink_muted);
        p.draw_text(
            title,
            FRect::new(cr.x + 42.0, cr.y + 10.0, cr.w - 200.0, 20.0),
            FontSpec::ui(font::HEADLINE, FontWeight::Semibold),
            pal.ink,
            TextAlign::Leading,
            true,
            false,
        );
        p.draw_text(
            why,
            FRect::new(cr.x + 42.0, cr.y + 30.0, cr.w - 200.0, 18.0),
            FontSpec::ui(font::CALLOUT, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );
        p.draw_text(
            detail,
            FRect::new(cr.x + 42.0, cr.y + 50.0, cr.w - 200.0, 18.0),
            FontSpec::ui(font::CAPTION, FontWeight::Regular),
            if ok { pal.ok_text } else { pal.accent_text },
            TextAlign::Leading,
            true,
            false,
        );
        let badge_r = FRect::new(cr.x + cr.w - 150.0, cr.y + 14.0, 136.0, 22.0);
        p.fill_rounded_rect(
            badge_r,
            11.0,
            if ok {
                pal.live.with_alpha(0.14)
            } else {
                pal.accent.with_alpha(0.16)
            },
        );
        p.draw_text(
            if ok { "Ready" } else { "Needs attention" },
            badge_r,
            FontSpec::ui(font::CAPTION, FontWeight::Semibold),
            if ok { pal.ok_text } else { pal.accent_text },
            TextAlign::Center,
            true,
            false,
        );
        if let Some((btn_lbl, uri)) = link {
            paint_secondary_button(
                p,
                pal,
                hits,
                FRect::new(cr.x + cr.w - 150.0, cr.y + 42.0, 136.0, 24.0),
                btn_lbl,
                None,
                "ob_open_win_settings",
                uri,
                false,
                false,
            );
        }
        y += 88.0;
    }

    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(x, y + 4.0, 130.0, 28.0),
        "Refresh checks",
        Some(IconKind::Refresh),
        "ob_refresh_readiness",
        "",
        false,
        false,
    );
    y + 42.0
}

fn paint_voice_step(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
    _interaction: &InteractionState,
) -> f32 {
    p.draw_text(
        "Hold",
        FRect::new(x, y + 2.0, 34.0, 24.0),
        FontSpec::ui(font::HEADLINE, FontWeight::Semibold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    let disp = CompanionSettings::display_shortcut(&model.settings.companion.talk);
    let kw = paint_keycap(p, pal, x + 38.0, y + 2.0, &disp, false);
    p.draw_text(
        "to talk, in any app.",
        FRect::new(x + 46.0 + kw, y + 2.0, 240.0, 24.0),
        FontSpec::ui(font::HEADLINE, FontWeight::Semibold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    y += 34.0;

    p.draw_text(
        "Speech to text (optional on-device Whisper models)",
        FRect::new(x, y, w, 20.0),
        FontSpec::ui(font::HEADLINE, FontWeight::Semibold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    y += 24.0;

    let card_h = (LOCAL_SPEECH_MODELS.len() + 1) as f32 * 40.0;
    let card = FRect::new(x, y, w, card_h);
    paint_card(p, pal, card, radius::CARD, false, None);
    for (idx, m) in LOCAL_SPEECH_MODELS.iter().enumerate() {
        let ry = card.y + idx as f32 * 40.0;
        if idx > 0 {
            paint_divider(p, pal, card.x + 12.0, ry, card.w - 24.0);
        }
        let st = model.speech_install.state(m.id);
        let in_use = model.settings.speech_model == m.id && st == SpeechModelState::Ready && model.settings.voice_local;
        p.draw_icon(
            if in_use { IconKind::Check } else { IconKind::Waveform },
            FRect::new(card.x + 12.0, ry + 13.0, 14.0, 14.0),
            if in_use { pal.live } else { pal.ink_muted },
        );
        p.draw_text(
            &format!("{} ({}) — {}", m.name, m.size, m.note),
            FRect::new(card.x + 34.0, ry, card.w - 170.0, 40.0),
            FontSpec::ui(
                font::CALLOUT,
                if in_use {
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
        let br = FRect::new(card.x + card.w - 122.0, ry + 8.0, 110.0, 24.0);
        match st {
            SpeechModelState::Ready => {
                if in_use {
                    paint_link_button(p, pal, hits, br, "In use (Remove)", "ob_remove_speech", m.id, true);
                } else {
                    paint_secondary_button(p, pal, hits, br, "Use", None, "ob_use_speech", m.id, false, false);
                }
            }
            SpeechModelState::Downloading(pct) => {
                p.fill_rounded_rect(FRect::new(br.x - 54.0, ry + 16.0, 48.0, 6.0), 3.0, pal.hairline_strong);
                p.fill_rounded_rect(
                    FRect::new(br.x - 54.0, ry + 16.0, 48.0 * pct.clamp(0.05, 1.0) as f32, 6.0),
                    3.0,
                    pal.accent,
                );
                paint_secondary_button(p, pal, hits, br, "Cancel", None, "ob_cancel_speech", "", false, false);
            }
            SpeechModelState::Checking => {
                paint_secondary_button(
                    p,
                    pal,
                    hits,
                    br,
                    "Checking...",
                    None,
                    "ob_refresh_speech",
                    m.id,
                    true,
                    false,
                );
            }
            SpeechModelState::Missing | SpeechModelState::Unavailable | SpeechModelState::Failed(_) => {
                paint_secondary_button(
                    p,
                    pal,
                    hits,
                    br,
                    if !model.speech_install.available || model.speech_install.needs_runtime {
                        "Unavailable"
                    } else {
                        "Install"
                    },
                    None,
                    "ob_install_speech",
                    m.id,
                    !model.speech_install.available || model.speech_install.needs_runtime,
                    false,
                );
            }
        }
    }

    // Cloud speech fallback row
    let cy = card.y + LOCAL_SPEECH_MODELS.len() as f32 * 40.0;
    paint_divider(p, pal, card.x + 12.0, cy, card.w - 24.0);
    let cloud_in_use = !model.settings.voice_local || model.settings.speech_model.is_empty();
    p.draw_icon(
        if cloud_in_use { IconKind::Check } else { IconKind::Cloud },
        FRect::new(card.x + 12.0, cy + 13.0, 14.0, 14.0),
        if cloud_in_use { pal.live } else { pal.ink_muted },
    );
    p.draw_text(
        "Use cloud speech to text instead (nothing downloaded)",
        FRect::new(card.x + 34.0, cy, card.w - 130.0, 40.0),
        FontSpec::ui(
            font::CALLOUT,
            if cloud_in_use {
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
    if !cloud_in_use {
        paint_secondary_button(
            p,
            pal,
            hits,
            FRect::new(card.x + card.w - 102.0, cy + 8.0, 90.0, 24.0),
            "Use cloud",
            None,
            "ob_use_cloud_speech",
            "",
            false,
            false,
        );
    }
    y += card_h + 14.0;

    // Spoken replies switch + test reply
    let scard = FRect::new(x, y, w, if model.settings.voice_on { 82.0 } else { 46.0 });
    paint_card(p, pal, scard, radius::CARD, false, None);
    p.draw_text(
        "Also speak replies (answers are always written on screen)",
        FRect::new(scard.x + 14.0, scard.y + 12.0, scard.w - 64.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Semibold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    paint_switch(
        p,
        pal,
        hits,
        scard.x + scard.w - 48.0,
        scard.y + 14.0,
        model.settings.voice_on,
        "ob_toggle_voice_on",
        "",
        false,
    );
    if model.settings.voice_on {
        paint_segmented(
            p,
            pal,
            hits,
            FRect::new(scard.x + 14.0, scard.y + 44.0, 220.0, 26.0),
            &[("system", "On this PC", true), ("openai", "OpenAI", true)],
            model.settings.voice_engine.as_str(),
            "ob_voice_engine",
        );
        paint_secondary_button(
            p,
            pal,
            hits,
            FRect::new(scard.x + 246.0, scard.y + 43.0, 148.0, 28.0),
            "Play a test reply",
            Some(IconKind::Play),
            "ob_play_test_reply",
            "",
            false,
            false,
        );
    }
    y + scard.h + 12.0
}

fn paint_practice_step(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    model: &AppModel,
    x: f32,
    mut y: f32,
    w: f32,
    _interaction: &InteractionState,
) -> f32 {
    // Interactive mini practice directory stage (nothing on user's PC is touched)
    let stage = FRect::new(x, y, w, 132.0);
    paint_card(p, pal, stage, radius::CARD, false, None);
    let hdr = FRect::new(stage.x + 1.0, stage.y + 1.0, stage.w - 2.0, 32.0);
    p.fill_rounded_rect(hdr, radius::CARD, pal.surface_raised);
    let sbar = FRect::new(stage.x + 14.0, stage.y + 6.0, 220.0, 20.0);
    p.fill_rounded_rect(sbar, 6.0, pal.surface);
    let highlighted = matches!(model.guide, super::model::GuidePhase::Running { step: 1..=2, .. });
    p.stroke_rounded_rect(
        sbar,
        6.0,
        if highlighted { pal.accent } else { pal.hairline_strong },
        if highlighted { 1.6 } else { 0.8 },
    );
    p.draw_text(
        match model.guide {
            super::model::GuidePhase::Running { step: 2.., .. } | super::model::GuidePhase::Done => "Design brief",
            _ => "Search directory",
        },
        FRect::new(sbar.x + 8.0, sbar.y, sbar.w - 16.0, sbar.h),
        FontSpec::ui(font::CAPTION, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    let items = ["Quarter Report.xlsx", "Design brief.md", "Meeting notes.txt"];
    for (i, item) in items.iter().enumerate() {
        let ir = FRect::new(stage.x + 14.0 + i as f32 * 214.0, stage.y + 46.0, 198.0, 68.0);
        let match_row = i == 1
            && matches!(
                model.guide,
                super::model::GuidePhase::Running { step: 2.., .. } | super::model::GuidePhase::Done
            );
        paint_card(p, pal, ir, 8.0, true, if match_row { Some(pal.accent) } else { None });
        p.draw_text(
            item,
            ir.inset(10.0, 10.0),
            FontSpec::ui(
                font::CALLOUT,
                if match_row {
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
    }
    let (bx, by) = match model.guide {
        super::model::GuidePhase::Idle => (stage.x + stage.w - 46.0, stage.y + 18.0),
        super::model::GuidePhase::Running { step: 0, .. } => (stage.x + stage.w * 0.55, stage.y + 38.0),
        super::model::GuidePhase::Running { step: 1, .. } => (sbar.x + sbar.w - 22.0, sbar.y + 10.0),
        super::model::GuidePhase::Running { .. } => (stage.x + 296.0, stage.y + 68.0),
        super::model::GuidePhase::Done => (stage.x + 318.0, stage.y + 72.0),
    };
    p.draw_drop_mark(
        bx,
        by,
        24.0,
        if model.guide.running() {
            BuddyState::Working
        } else {
            BuddyState::Idle
        },
        pal,
        0.9,
    );
    y += 142.0;

    paint_secondary_button(
        p,
        pal,
        hits,
        FRect::new(x, y, 118.0, 28.0),
        if model.guide == super::model::GuidePhase::Idle {
            "Show me"
        } else {
            "Run again"
        },
        Some(IconKind::Play),
        "ob_run_practice_guide",
        "",
        model.guide.running(),
        false,
    );
    p.draw_text(
        model.guide.caption(),
        FRect::new(x + 128.0, y, w - 128.0, 28.0),
        FontSpec::ui(font::CALLOUT, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    y += 36.0;

    let has_key = model.has_provider_key();
    let dry_label = if has_key {
        "Or try a dry run on your own screen"
    } else {
        "Or try \"scroll down\" on your screen"
    };
    paint_link_button(
        p,
        pal,
        hits,
        FRect::new(x, y, 250.0, 22.0),
        dry_label,
        "ob_try_dry_run",
        "",
        true,
    );
    let demo_msg = match &model.demo {
        DemoPhase::Idle => String::new(),
        DemoPhase::Running => "Running dry run...".into(),
        DemoPhase::Done { planned, said } => format!(
            "Planned {planned} step(s){}",
            said.as_deref().map(|s| format!(": {s}")).unwrap_or_default()
        ),
        DemoPhase::Failed(e) => e.clone(),
    };
    if !demo_msg.is_empty() {
        p.draw_text(
            &demo_msg,
            FRect::new(x + 258.0, y, w - 258.0, 22.0),
            FontSpec::ui(font::CALLOUT, FontWeight::Regular),
            pal.ink_muted,
            TextAlign::Leading,
            true,
            false,
        );
    }
    y += 30.0;

    p.draw_text(
        "Mode",
        FRect::new(x, y + 4.0, 48.0, 22.0),
        FontSpec::ui(font::LABEL, FontWeight::Semibold),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    paint_segmented(
        p,
        pal,
        hits,
        FRect::new(x + 56.0, y, 360.0, 28.0),
        &[
            ("background", "Background: acts for you", true),
            ("guide", "Guide: points, you click", true),
        ],
        model.settings.mode.as_str(),
        "ob_pick_mode",
    );
    y += 38.0;

    let kw1 = paint_keycap(p, pal, x, y + 2.0, "Esc", true);
    let _kw2 = paint_keycap(p, pal, x + kw1 + 4.0, y + 2.0, "Esc", true);
    p.draw_text(
        "Press Esc twice to stop everything, any time.",
        FRect::new(x + 76.0, y, w - 76.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Semibold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    y += 26.0;
    p.draw_icon(IconKind::Shield, FRect::new(x + 4.0, y + 4.0, 14.0, 14.0), pal.accent);
    p.draw_text(
        if model.settings.confirm_risky {
            "It asks first before sends, deletes, purchases, payments and passwords."
        } else {
            "Asking first is off. Turn it on in Settings > Safety."
        },
        FRect::new(x + 28.0, y, w - 28.0, 22.0),
        FontSpec::ui(font::BODY, FontWeight::Regular),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    y += 30.0;

    let card = FRect::new(x, y, w, 74.0);
    paint_card(p, pal, card, radius::CARD, false, None);
    p.draw_text(
        "Open Voxis at login",
        FRect::new(card.x + 14.0, card.y + 8.0, card.w - 64.0, 20.0),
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
        card.x + card.w - 48.0,
        card.y + 9.0,
        model.launch_at_login,
        "ob_toggle_login",
        "",
        false,
    );
    paint_divider(p, pal, card.x + 14.0, card.y + 37.0, card.w - 28.0);
    p.draw_text(
        "Remember my recent tasks (kept locally on this PC)",
        FRect::new(card.x + 14.0, card.y + 45.0, card.w - 64.0, 20.0),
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
        card.x + card.w - 48.0,
        card.y + 46.0,
        model.settings.companion.memory_enabled,
        "ob_toggle_memory",
        "",
        false,
    );
    y + 84.0
}

pub fn paint_disclosure_dialog(p: &Painter<'_>, pal: &Palette, hits: &mut HitMap, model: &AppModel, w: f32, h: f32) {
    p.fill_rect(FRect::new(0.0, 0.0, w, h), pal.surface);
    p.draw_drop_mark(24.0, 22.0, 28.0, BuddyState::Idle, pal, 0.9);
    p.draw_text(
        "Before Voxis starts",
        FRect::new(62.0, 22.0, w - 86.0, 28.0),
        FontSpec::ui(font::TITLE, FontWeight::Semibold),
        pal.ink,
        TextAlign::Leading,
        true,
        false,
    );
    p.draw_text(
        &model.disclosure_text(),
        FRect::new(24.0, 62.0, w - 48.0, 74.0),
        FontSpec::ui(font::BODY, FontWeight::Regular),
        pal.ink,
        TextAlign::Leading,
        false,
        true,
    );
    let sub_text = if model.settings.capture_mode == CaptureMode::App {
        model.sending_text()
    } else {
        Disclosure::PRIVATE_MODE_HINT.to_string()
    };
    p.draw_text(
        &sub_text,
        FRect::new(24.0, 146.0, w - 48.0, 36.0),
        FontSpec::ui(font::CALLOUT, FontWeight::Regular),
        pal.ink_muted,
        TextAlign::Leading,
        false,
        true,
    );
    let app_missing = model.settings.capture_mode == CaptureMode::App && model.shared_app().is_none();
    paint_primary_button(
        p,
        pal,
        hits,
        FRect::new(24.0, h - 54.0, 128.0, 30.0),
        "I understand",
        "disc_accept",
        "",
        app_missing,
        false,
    );
    paint_link_button(
        p,
        pal,
        hits,
        FRect::new(164.0, h - 54.0, 196.0, 30.0),
        if model.settings.capture_mode == CaptureMode::Screen {
            "Use Private mode instead"
        } else {
            "Share the whole screen"
        },
        "disc_toggle_mode",
        "",
        false,
    );
}

pub fn handle_onboarding_event(model: &mut AppModel, ev: &ViewEvent) -> bool {
    let facts = model.onboarding_facts();
    match ev {
        ViewEvent::Click { id, arg, .. } => {
            model.active_field = if *id == "field_ob_key" {
                ActiveField::OnboardingApiKey
            } else {
                ActiveField::None
            };
            model.onboarding_key_draft.focused = model.active_field == ActiveField::OnboardingApiKey;
            if *id != "ob_toggle_app_dropdown" {
                model.dropdown_open = None;
            }
            match *id {
                "field_ob_key" => {}
                "ob_jump_step" => {
                    if let Some(st) = OnboardingStep::from_key(arg)
                        && model.onboarding.can_enter(st, facts)
                    {
                        model.onboarding.step = st;
                        model.settings.onboarding_step = Some(st.key().into());
                    }
                }
                "ob_back" => {
                    if model.onboarding.back() {
                        model.settings.onboarding_step = Some(model.onboarding.step.key().into());
                    }
                }
                "ob_skip" => {
                    if model.onboarding.skip(facts) {
                        model.settings.onboarding_step = Some(model.onboarding.step.key().into());
                    }
                }
                "ob_next" => {
                    if model.onboarding.step == OnboardingStep::Practice {
                        model.onboarding.finished = true;
                        model.settings.onboarded = true;
                        model.settings.onboarding_step = None;
                        model.onboarding_open = false;
                        if model.disclosure_accepted() && model.settings.mode != Mode::Guide {
                            model.settings.drive_consent = true;
                            model.settings.mode = Mode::Drive;
                        }
                        model.push_cmd(UiCommand::SaveSettings);
                        model.push_cmd(UiCommand::ConnectBrain);
                        model.push_cmd(UiCommand::OpenCommandBox);
                    } else if model.onboarding.next(facts) {
                        model.settings.onboarding_step = Some(model.onboarding.step.key().into());
                        model.push_cmd(UiCommand::SaveSettings);
                    }
                }
                "ob_first_look" => model.push_cmd(UiCommand::AcceptFirstLook),
                "ob_probe_agents" => model.push_cmd(UiCommand::ProbeAgents),
                "ob_pick_provider" => {
                    model.onboarding_key_check = KeyCheckPhase::Idle;
                    model.onboarding_key_draft.set_text("");
                    model.push_cmd(UiCommand::ChooseProvider(arg.clone()));
                }
                "ob_cli_signin" => {
                    let cli = match arg.as_str() {
                        "claude" => AgentCli::Claude,
                        "agy" => AgentCli::Antigravity,
                        _ => AgentCli::Codex,
                    };
                    model.push_cmd(UiCommand::BeginAgentSignIn(cli));
                }
                "ob_toggle_manual" => {
                    let cur = model.manual_open.unwrap_or(true);
                    model.manual_open = Some(!cur);
                }
                "ob_check_save_key" => {
                    let val = model.onboarding_key_draft.text.trim().to_string();
                    model.onboarding_key_check = KeyCheckPhase::Checking;
                    model.push_cmd(UiCommand::CheckAndSaveKey {
                        account: arg.clone(),
                        provider: model.settings.provider.clone(),
                        value: val,
                    });
                }
                "ob_use_demo" => model.push_cmd(UiCommand::ChooseProvider("Demo".into())),
                "ob_capture_mode" => model.push_cmd(UiCommand::SetCaptureMode(CaptureMode::parse(arg))),
                "ob_toggle_app_dropdown" => {
                    model.dropdown_open = if model.dropdown_open == Some("ob_private_app") {
                        None
                    } else {
                        Some("ob_private_app")
                    };
                }
                "ob_pick_private_app" => model.push_cmd(UiCommand::SetPrivateApp(arg.clone())),
                "ob_accept_disclosure" => model.push_cmd(UiCommand::AcceptDisclosure),
                "ob_open_win_settings" => {
                    if arg == "ms-settings:privacy-microphone" {
                        model.push_cmd(UiCommand::OpenWindowsSettings("ms-settings:privacy-microphone"));
                    }
                }
                "ob_refresh_readiness" => model.push_cmd(UiCommand::RefreshReadiness),
                "ob_install_speech" => model.push_cmd(UiCommand::InstallSpeechModel(arg.clone())),
                "ob_remove_speech" => model.push_cmd(UiCommand::RemoveSpeechModel(arg.clone())),
                "ob_cancel_speech" => model.push_cmd(UiCommand::CancelSpeechInstall),
                "ob_use_speech" => model.push_cmd(UiCommand::SelectSpeechModel(arg.clone())),
                "ob_use_cloud_speech" => model.push_cmd(UiCommand::SelectSpeechModel(String::new())),
                "ob_toggle_voice_on" => {
                    model.settings.voice_on = !model.settings.voice_on;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "ob_voice_engine" => {
                    model.settings.voice_engine = VoiceEngine::parse(arg);
                    model.push_cmd(UiCommand::SaveSettings);
                }
                "ob_play_test_reply" => model.push_cmd(UiCommand::PlayTestReply),
                "ob_run_practice_guide" => model.push_cmd(UiCommand::StartPracticeGuide),
                "ob_try_dry_run" => {
                    if model.has_provider_key() {
                        model.push_cmd(UiCommand::RunDemo);
                    } else {
                        model.push_cmd(UiCommand::RunInstantDemo);
                    }
                }
                "ob_pick_mode" => {
                    if let Some(m) = Mode::parse(arg) {
                        model.push_cmd(UiCommand::SetMode(m));
                    }
                }
                "ob_toggle_login" => model.push_cmd(UiCommand::SetLaunchAtLogin(!model.launch_at_login)),
                "ob_toggle_memory" => {
                    model.settings.companion.memory_enabled = !model.settings.companion.memory_enabled;
                    model.push_cmd(UiCommand::SaveSettings);
                }
                _ => return false,
            }
            true
        }
        ViewEvent::KeyDown { vk, ctrl, .. } => {
            if model.active_field == ActiveField::OnboardingApiKey {
                return handle_text_key(&mut model.onboarding_key_draft, *vk, *ctrl);
            }
            false
        }
        ViewEvent::Char { ch } => {
            if model.active_field == ActiveField::OnboardingApiKey {
                return handle_text_char(&mut model.onboarding_key_draft, *ch);
            }
            false
        }
        ViewEvent::Closed => {
            model.onboarding_open = false;
            true
        }
        ViewEvent::LostFocus => false,
    }
}

pub fn handle_disclosure_event(model: &mut AppModel, ev: &ViewEvent) -> bool {
    match ev {
        ViewEvent::Click { id, .. } => match *id {
            "disc_accept" => {
                model.push_cmd(UiCommand::AcceptDisclosure);
                model.disclosure_open = false;
                true
            }
            "disc_toggle_mode" => {
                let next = if model.settings.capture_mode == CaptureMode::Screen {
                    CaptureMode::App
                } else {
                    CaptureMode::Screen
                };
                model.push_cmd(UiCommand::SetCaptureMode(next));
                true
            }
            _ => false,
        },
        ViewEvent::Closed => {
            model.disclosure_open = false;
            model.push_cmd(UiCommand::DismissDisclosure);
            true
        }
        _ => false,
    }
}

pub fn render_onboarding_surface(
    engine: &D2DEngine,
    model: &AppModel,
    pal: &Palette,
    scale: f32,
) -> Result<RenderSurface, String> {
    let mut hits = HitMap::default();
    let mut inter = InteractionState::default();
    render_offscreen(engine, ONBOARDING_WIDTH, ONBOARDING_HEIGHT, scale, |p| {
        paint_onboarding(
            p,
            pal,
            &mut hits,
            model,
            ONBOARDING_WIDTH,
            ONBOARDING_HEIGHT,
            &mut inter,
        );
    })
}
