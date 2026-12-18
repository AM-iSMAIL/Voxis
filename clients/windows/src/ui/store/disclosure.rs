//! Disclosure formatting and recipient consent delegation using shared core rules.

pub use voxis_client_core::consent::ConsentSet as Consent;
use voxis_client_core::disclosure as core_disclosure;

use super::{CaptureMode, provider_by_name};

pub struct Disclosure;

impl Disclosure {
    pub const ON_DEVICE_SPEECH: &'static str = "If your speech setting cannot turn a push to talk into text, Windows speech recognition can run locally. Nothing is sent for that.";
    pub const PRIVATE_MODE_HINT: &'static str = "Private mode sends only the windows of one app you pick.";
    pub const MEMORY_SENT: &'static str = "Memory is on: your requests also carry a short list of your recent tasks and stated preferences, kept only on this PC.";
    pub const MEMORY_LOCAL: &'static str =
        "Memory is on: your recent tasks and stated preferences stay on this PC.";

    pub fn company(vendor: &str) -> Option<&'static str> {
        core_disclosure::company(vendor)
    }

    pub fn spec_recipient(spec: &str) -> Option<String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (vendor_raw, rest) = trimmed.split_once(':').unwrap_or((trimmed, ""));
        let vendor = vendor_raw.trim().to_ascii_lowercase();
        if core_disclosure::is_offline_vendor(&vendor) || core_disclosure::is_self_hosted_vendor(&vendor) {
            return None;
        }
        if vendor == "structured" {
            return Self::spec_recipient(rest);
        }
        if (vendor == "jev" || vendor == "typesafe") && rest.trim().to_ascii_lowercase().starts_with("openrouter:") {
            return Some("OpenRouter".into());
        }
        let company = Self::company(&vendor)?;
        if let Some(routed) = Self::model_company(rest.trim())
            && routed != company
        {
            return Some(format!("{company} ({routed} model)"));
        }
        Some(company.to_string())
    }

    pub fn model_company(model: &str) -> Option<&'static str> {
        core_disclosure::model_company(model)
    }

    pub fn planner_name(provider: &str, model: Option<&str>) -> Option<String> {
        let company = Self::company(provider_by_name(provider).vendor)?;
        if let Some(m) = model
            && let Some(routed) = Self::model_company(m)
            && routed != company
        {
            return Some(format!("{company} ({routed} model)"));
        }
        Some(company.to_string())
    }

    pub fn is_loopback(host: &str) -> bool {
        core_disclosure::is_loopback(host)
    }

    pub fn recipients(
        provider: &str,
        model: Option<&str>,
        live_provider: Option<&str>,
        grounder: Option<&str>,
        stt: Option<&str>,
        openai_tts: bool,
        voice_local: bool,
    ) -> Vec<String> {
        let mut out = Vec::new();
        let mut add = |name: Option<String>| {
            if let Some(n) = name
                && !out.contains(&n)
            {
                out.push(n);
            }
        };
        add(Self::planner_name(provider, model));
        if let Some(g) = grounder {
            add(Self::spec_recipient(g));
        }
        if !voice_local {
            if let Some(live) = live_provider {
                add(Self::spec_recipient(live));
            }
            if let Some(stt_spec) = stt {
                add(Self::spec_recipient(stt_spec));
            }
        }
        if openai_tts {
            add(Some("OpenAI".into()));
        }
        out
    }

    pub fn list(names: &[String]) -> String {
        match names.len() {
            0 => String::new(),
            1 => names[0].clone(),
            n => format!("{} and {}", names[..n - 1].join(", "), names[n - 1]),
        }
    }

    pub fn first_run(recipients: &[String], voice_local: bool, memory_on: bool) -> String {
        if recipients.is_empty() {
            let base = "Voxis reads your screen, your voice and the text of the app you are using on this PC only, while it is running.";
            return if memory_on {
                format!("{base} {}", Self::MEMORY_LOCAL)
            } else {
                base.to_string()
            };
        }
        let base = if voice_local {
            format!(
                "Voxis sends your screen and the text of the app you are using to {}, while it is running. Your voice stays on this PC.",
                Self::list(recipients)
            )
        } else {
            format!(
                "Voxis sends your screen, your voice and the text of the app you are using to {}, while it is running.",
                Self::list(recipients)
            )
        };
        if memory_on {
            format!("{base} {}", Self::MEMORY_SENT)
        } else {
            base
        }
    }

    pub fn menu_bar_title(
        capture: CaptureMode,
        target_app: Option<&str>,
        recipients: &[String],
        active: bool,
    ) -> String {
        let app = target_app.map(str::trim).filter(|s| !s.is_empty());
        if capture == CaptureMode::App && app.is_none() {
            return "Private: no app picked".into();
        }
        if recipients.is_empty() {
            return "Stays on this PC".into();
        }
        if !active {
            return format!("Shared with {} when you ask", Self::list(recipients));
        }
        format!(
            "{} -> {}",
            if capture == CaptureMode::Screen {
                "Screen"
            } else {
                app.unwrap_or("")
            },
            recipients.join(", ")
        )
    }

    pub fn indicator(
        capture: CaptureMode,
        target_app: Option<&str>,
        recipients: &[String],
        active: bool,
        voice_local: bool,
    ) -> String {
        let stays = if voice_local {
            "; your voice stays on this PC"
        } else {
            ""
        };
        match capture {
            CaptureMode::Screen => {
                if recipients.is_empty() {
                    return "Your screen, voice and app text stay on this PC".into();
                }
                if voice_local {
                    if active {
                        format!("Sending your screen and app text to {}{stays}", Self::list(recipients))
                    } else {
                        format!(
                            "Shared with {} when you ask: your screen and app text{stays}",
                            Self::list(recipients)
                        )
                    }
                } else if active {
                    format!("Sending your screen, voice and app text to {}", Self::list(recipients))
                } else {
                    format!(
                        "Shared with {} when you ask: your screen, voice and app text",
                        Self::list(recipients)
                    )
                }
            }
            CaptureMode::App => {
                let Some(app) = target_app.map(str::trim).filter(|s| !s.is_empty()) else {
                    return "Private mode: pick an app to share in Settings".into();
                };
                if recipients.is_empty() {
                    return format!("Private: only {app}, and it stays on this PC");
                }
                if active {
                    format!("Private: sending only {app} to {}{stays}", Self::list(recipients))
                } else {
                    format!(
                        "Private: {app} only, shared with {} when you ask{stays}",
                        Self::list(recipients)
                    )
                }
            }
        }
    }

    pub fn notes_recipient(provider: &str, model: Option<&str>) -> Option<String> {
        if provider_by_name(provider).vendor == "ollama" {
            return None;
        }
        Self::planner_name(provider, model)
    }

    pub fn app_notes_line(recipient: Option<&str>) -> String {
        match recipient {
            None => "Notes for one app stay on this PC: the model you picked runs here.".into(),
            Some(r) => format!(
                "Notes for one app go to {r} with requests while that app is the one Voxis works in or the one in front."
            ),
        }
    }
}
