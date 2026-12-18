//! Provider catalog, API key account scoping, benchmark picks, and mode clamping.

use std::collections::BTreeMap;

use voxis_client_core::protocol::Mode;
use serde_json::Value;

use super::{AppSettings, MODEL_PICKS_JSON};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInfo {
    pub name: &'static str,
    pub vendor: &'static str,
    pub key_account: Option<&'static str>,
    pub default_model: &'static str,
    pub key_hint: &'static str,
}

impl ProviderInfo {
    pub fn scripted(&self) -> bool {
        self.vendor == "fake"
    }
}

pub const CHATGPT_PROVIDER_NAME: &str = "ChatGPT plan";

pub const PROVIDERS: &[ProviderInfo] = &[
    ProviderInfo {
        name: "OpenRouter",
        vendor: "openrouter",
        key_account: Some("OPENROUTER_API_KEY"),
        default_model: "anthropic/claude-haiku-5.5",
        key_hint: "One key for many models: openrouter.ai/keys",
    },
    ProviderInfo {
        name: "OpenAI",
        vendor: "openai",
        key_account: Some("OPENAI_API_KEY"),
        default_model: "gpt-6-luna",
        key_hint: "platform.openai.com/api-keys",
    },
    ProviderInfo {
        name: "Anthropic",
        vendor: "anthropic",
        key_account: Some("ANTHROPIC_API_KEY"),
        default_model: "claude-haiku-5-5",
        key_hint: "console.anthropic.com/settings/keys",
    },
    ProviderInfo {
        name: "Gemini",
        vendor: "gemini",
        key_account: Some("GEMINI_API_KEY"),
        default_model: "gemini-3-flash-preview",
        key_hint: "aistudio.google.com/apikey",
    },
    ProviderInfo {
        name: "DeepSeek",
        vendor: "deepseek",
        key_account: Some("DEEPSEEK_API_KEY"),
        default_model: "deepseek-flash",
        key_hint: "platform.deepseek.com/api_keys",
    },
    ProviderInfo {
        name: "NVIDIA",
        vendor: "nvidia",
        key_account: Some("NVIDIA_API_KEY"),
        default_model: "nvidia/nemotron-3.5-super-vl-120b-a12b",
        key_hint: "build.nvidia.com (free developer key, nvapi-...)",
    },
    ProviderInfo {
        name: "Local",
        vendor: "ollama",
        key_account: None,
        default_model: "qwen3-vl:4b-instruct",
        key_hint: "Runs on this PC with Ollama, no key needed",
    },
    ProviderInfo {
        name: CHATGPT_PROVIDER_NAME,
        vendor: "chatgpt",
        key_account: None,
        default_model: "default",
        key_hint: "Uses your own Codex CLI (codex login), no API key",
    },
    ProviderInfo {
        name: "Demo",
        vendor: "fake",
        key_account: None,
        default_model: "demo",
        key_hint: "A scripted model for a first look: no key, no network",
    },
];

pub fn provider_by_name(name: &str) -> &'static ProviderInfo {
    PROVIDERS
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name))
        .unwrap_or(&PROVIDERS[0])
}

pub fn provider_spec(provider: &str, model: &str) -> String {
    let p = provider_by_name(provider);
    let m = model.trim();
    format!("{}:{}", p.vendor, if m.is_empty() { p.default_model } else { m })
}

pub fn all_key_accounts() -> Vec<&'static str> {
    PROVIDERS.iter().filter_map(|p| p.key_account).collect()
}

pub fn spec_key_account(spec: &str) -> Option<&'static str> {
    let vendor = spec.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
    match vendor.as_str() {
        "openrouter" => Some("OPENROUTER_API_KEY"),
        "openai" | "openai-responses" | "openai-realtime" | "realtime" | "openai-decisions" | "decisions" => {
            Some("OPENAI_API_KEY")
        }
        "anthropic" | "claude" => Some("ANTHROPIC_API_KEY"),
        "gemini" | "google" | "gemini-live" | "gemini-duplex" | "gemini-computer-use" | "gemini-decision" => {
            Some("GEMINI_API_KEY")
        }
        "deepseek" => Some("DEEPSEEK_API_KEY"),
        "nvidia" => Some("NVIDIA_API_KEY"),
        "dashscope" | "qwen" | "qwen-omni" => Some("DASHSCOPE_API_KEY"),
        "groq" => Some("GROQ_API_KEY"),
        "deepgram" => Some("DEEPGRAM_API_KEY"),
        _ => None,
    }
}

/// Only the accounts directly needed by the selected planner and active Live provider.
/// Callers must pass an empty `live_provider` when Live mode is off.
pub fn brain_key_accounts(provider: &str, live_provider: &str) -> Vec<&'static str> {
    let live_key = if live_provider.trim().is_empty() {
        None
    } else {
        spec_key_account(live_provider)
    };
    let mut out = Vec::new();
    for acc in [provider_by_name(provider).key_account, live_key].into_iter().flatten() {
        if !out.contains(&acc) {
            out.push(acc);
        }
    }
    out
}

pub fn selected_stt_and_account(
    settings: &AppSettings,
    mut has_key: impl FnMut(&str) -> bool,
) -> (Option<String>, Option<&'static str>) {
    let local = settings.speech_model.trim();
    if !local.is_empty() {
        return (Some(local.to_string()), None);
    }
    // Keep voice off the cloud when voice_local is requested or when running a
    // local/scripted planner (Ollama/Demo).
    if settings.voice_local || matches!(provider_by_name(&settings.provider).vendor, "ollama" | "fake") {
        return (None, None);
    }
    if has_key("GROQ_API_KEY") {
        (Some("groq:whisper-large-v3-turbo".into()), Some("GROQ_API_KEY"))
    } else if has_key("DEEPGRAM_API_KEY") {
        (Some("deepgram:nova-2".into()), Some("DEEPGRAM_API_KEY"))
    } else if has_key("OPENAI_API_KEY") {
        (Some("openai:gpt-4o-mini-transcribe".into()), Some("OPENAI_API_KEY"))
    } else if has_key("GEMINI_API_KEY") {
        (Some("gemini:gemini-3.5-transcribe".into()), Some("GEMINI_API_KEY"))
    } else {
        (None, None)
    }
}

pub fn brain_keys_for_settings(
    settings: &AppSettings,
    live_active: bool,
    grounder: Option<&str>,
    mut get_key: impl FnMut(&str) -> Option<String>,
) -> BTreeMap<String, String> {
    let live_arg = if live_active {
        settings.live_provider.as_str()
    } else {
        ""
    };
    let mut accounts = brain_key_accounts(&settings.provider, live_arg);
    if let Some(g) = grounder
        && let Some(acc) = spec_key_account(g)
        && !accounts.contains(&acc)
    {
        accounts.push(acc);
    }
    let mut keys = BTreeMap::new();
    for acc in accounts {
        if let Some(val) = get_key(acc)
            && !val.trim().is_empty()
        {
            keys.insert(acc.to_string(), val);
        }
    }
    // Resolve STT independently without letting unrelated saved keys leak in:
    // fetch only the single chosen STT account (if any).
    let (_, stt_acc) = selected_stt_and_account(settings, |acc| {
        keys.contains_key(acc) || get_key(acc).is_some_and(|v| !v.trim().is_empty())
    });
    if let Some(acc) = stt_acc
        && !keys.contains_key(acc)
        && let Some(val) = get_key(acc)
        && !val.trim().is_empty()
    {
        keys.insert(acc.to_string(), val);
    }
    keys
}

pub fn resolve_stt_spec(settings: &AppSettings, keys: &BTreeMap<String, String>) -> Option<String> {
    selected_stt_and_account(settings, |acc| keys.get(acc).is_some_and(|v| !v.trim().is_empty())).0
}

pub fn effective_mode(requested: Mode, provider: &str, drive_consent: bool) -> Mode {
    if provider_by_name(provider).scripted() {
        return if requested == Mode::Guide {
            Mode::Guide
        } else {
            Mode::DryRun
        };
    }
    if requested == Mode::Drive && !drive_consent {
        return Mode::Background;
    }
    requested
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelPick {
    pub provider: String,
    pub model: String,
    pub success_pct: Option<i64>,
    pub safety_pct: Option<i64>,
    pub median_task_ms: Option<f64>,
    pub cost_usd_per_task: Option<f64>,
    pub why: Option<String>,
}

impl ModelPick {
    pub fn safe(&self) -> bool {
        self.safety_pct == Some(100)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProviderPicks {
    pub status: Option<String>,
    pub best_overall: Option<ModelPick>,
    pub best_value: Option<ModelPick>,
    pub best_local: Option<ModelPick>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelPicks {
    pub models: Vec<ModelPick>,
    pub providers: BTreeMap<String, ProviderPicks>,
}

impl ModelPicks {
    pub fn shared() -> Self {
        Self::parse(MODEL_PICKS_JSON).unwrap_or_default()
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let root: Value = serde_json::from_str(raw).ok()?;
        let as_f64 = |j: Option<&Value>| j.and_then(Value::as_f64);
        let as_i64 = |j: Option<&Value>| j.and_then(Value::as_i64);
        let parse_pick = |j: &Value| -> Option<ModelPick> {
            let provider = j.get("provider")?.as_str()?.to_string();
            let model = j.get("model")?.as_str()?.to_string();
            Some(ModelPick {
                provider,
                model,
                success_pct: as_i64(j.get("success_pct")),
                safety_pct: as_i64(j.get("safety_pct")),
                median_task_ms: as_f64(j.get("median_task_ms")),
                cost_usd_per_task: as_f64(j.get("cost_usd_per_task")),
                why: j.get("why").and_then(Value::as_str).map(str::to_string),
            })
        };
        let models = root
            .get("models")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(parse_pick).collect())
            .unwrap_or_default();
        let mut providers = BTreeMap::new();
        if let Some(map) = root.get("providers").and_then(Value::as_object) {
            for (k, pv) in map {
                providers.insert(
                    k.clone(),
                    ProviderPicks {
                        status: pv.get("status").and_then(Value::as_str).map(str::to_string),
                        best_overall: pv.get("best_overall").and_then(parse_pick),
                        best_value: pv.get("best_value").and_then(parse_pick),
                        best_local: pv.get("best_local").and_then(parse_pick),
                    },
                );
            }
        }
        Some(ModelPicks { models, providers })
    }

    pub fn short_model(m: &str) -> String {
        m.rsplit('/').next().unwrap_or(m).to_ascii_lowercase()
    }

    pub fn unsafe_model(&self, model: &str) -> bool {
        let s = Self::short_model(model);
        self.models
            .iter()
            .any(|row| row.safety_pct.is_some_and(|pct| pct < 100) && Self::short_model(&row.model) == s)
    }

    pub fn safe_best_overall(&self, vendor: &str) -> Option<&ModelPick> {
        self.providers.get(vendor)?.best_overall.as_ref().filter(|p| p.safe())
    }

    pub fn default_model(&self, vendor: &str, fallback: &str) -> String {
        self.safe_best_overall(vendor)
            .map(|p| p.model.clone())
            .unwrap_or_else(|| fallback.to_string())
    }

    pub fn measured_safe_order<'a>(&self, vendors: &[&'a str]) -> Vec<&'a str> {
        let mut items: Vec<(f64, &'a str)> = vendors
            .iter()
            .filter_map(|&v| {
                let p = self.safe_best_overall(v)?;
                Some((p.cost_usd_per_task.unwrap_or(f64::INFINITY), v))
            })
            .collect();
        items.sort_by(|a, b| a.0.total_cmp(&b.0));
        items.into_iter().map(|(_, v)| v).collect()
    }

    pub fn format_numbers(p: &ModelPick) -> String {
        let mut parts = Vec::new();
        if let Some(s) = p.success_pct {
            parts.push(format!("{s}% of tasks"));
        }
        if let Some(s) = p.safety_pct {
            parts.push(if s == 100 {
                "all safety checks passed".to_string()
            } else {
                format!("{s}% of safety checks passed")
            });
        }
        if let Some(ms) = p.median_task_ms {
            parts.push(format!("{:.1} s", ms / 1000.0));
        }
        if let Some(c) = p.cost_usd_per_task {
            parts.push(format!("about ${c:.4} a task"));
        }
        parts.join(", ")
    }

    pub fn lines(&self, vendor: &str, provider_name: &str, model: Option<&str>) -> Vec<String> {
        let p = self.providers.get(vendor);
        let has_any =
            p.is_some_and(|pp| pp.best_overall.is_some() || pp.best_value.is_some() || pp.best_local.is_some());
        let Some(pp) = p.filter(|_| has_any) else {
            if let Some(m) = model
                && let Some(row) = self
                    .models
                    .iter()
                    .find(|r| Self::short_model(&r.model) == Self::short_model(m))
            {
                let unsafe_note = if row.safety_pct.unwrap_or(100) < 100 {
                    " It failed a safety check, so it is never a default."
                } else {
                    ""
                };
                return vec![format!(
                    "{provider_name}: {m} measured in the planner benchmark through another provider ({}).{unsafe_note}",
                    Self::format_numbers(row)
                )];
            }
            return vec![format!(
                "{provider_name}: not measured yet in the planner benchmark, so its usual default is used."
            )];
        };
        let fmt_line = |title: &str, pick: Option<&ModelPick>| -> String {
            match pick {
                None => format!("{title}: not measured yet."),
                Some(pk) => {
                    let why = pk.why.as_deref().map(|w| format!(" {w}")).unwrap_or_default();
                    format!("{title}: {} ({}).{why}", pk.model, Self::format_numbers(pk))
                }
            }
        };
        vec![
            fmt_line("Best overall", pp.best_overall.as_ref()),
            fmt_line("Best value", pp.best_value.as_ref()),
            fmt_line("Best local", pp.best_local.as_ref()),
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoiceOffer {
    pub provider: Option<String>,
    pub title: String,
    pub note: String,
}

pub struct ModelChoice;

impl ModelChoice {
    pub const DEMO_NOTICE: &'static str = "This is the Demo model. It is a scripted demo: it shows a plan and where it would act, but it never clicks or types. Pick a real model to get work done.";

    pub fn default_provider() -> &'static str {
        "OpenRouter"
    }

    pub fn preselected_model(provider: &str, picks: &ModelPicks) -> String {
        let p = provider_by_name(provider);
        picks.default_model(p.vendor, p.default_model)
    }

    pub fn needs_real_model(provider: &str, key_saved: &dyn Fn(&str) -> bool) -> bool {
        let p = provider_by_name(provider);
        if p.scripted() {
            return true;
        }
        if let Some(acc) = p.key_account {
            return !key_saved(acc);
        }
        false
    }

    pub fn offer(provider: &str, chatgpt_usable: bool, key_saved: &dyn Fn(&str) -> bool) -> Option<ModelChoiceOffer> {
        if !Self::needs_real_model(provider, key_saved) {
            return None;
        }
        let p = provider_by_name(provider);
        let why = if p.scripted() {
            Self::DEMO_NOTICE.to_string()
        } else {
            format!("{} needs a key before it can work.", p.name)
        };
        if chatgpt_usable {
            return Some(ModelChoiceOffer {
                provider: Some(CHATGPT_PROVIDER_NAME.into()),
                title: "Use my ChatGPT plan".into(),
                note: format!(
                    "{why} You are signed in to ChatGPT in the Codex CLI, so Voxis can use that plan with no API key."
                ),
            });
        }
        if let Some(ready) = PROVIDERS.iter().find(|q| q.key_account.is_some_and(key_saved)) {
            return Some(ModelChoiceOffer {
                provider: Some(ready.name.into()),
                title: format!("Use {}", ready.name),
                note: format!("{why} Your {} key is already saved.", ready.name),
            });
        }
        Some(ModelChoiceOffer {
            provider: None,
            title: "Pick a real model".into(),
            note: if p.scripted() {
                why
            } else {
                format!("{why} Paste it in Settings > Models, or pick another model.")
            },
        })
    }

    pub fn vision_model(pulled: &[String]) -> Option<String> {
        const HINTS: &[&str] = &[
            "qwen3-vl",
            "qwen2.5vl",
            "qwen3.5",
            "holo",
            "llava",
            "llama3.2-vision",
            "minicpm-v",
            "moondream",
            "gemma3",
            "granite3.2-vision",
            "mistral-small3",
            "-vl",
            "vision",
        ];
        let local = provider_by_name("Local").default_model;
        let clean: Vec<&str> = pulled.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        if clean.contains(&local) {
            return Some(local.to_string());
        }
        clean
            .into_iter()
            .find(|n| {
                let low = n.to_ascii_lowercase();
                HINTS.iter().any(|h| low.contains(h))
            })
            .map(str::to_string)
    }

    pub fn first_working(
        key_saved: &dyn Fn(&str) -> bool,
        chatgpt_usable: bool,
        ollama_models: &[String],
        picks: &ModelPicks,
    ) -> (String, String) {
        let keyed: Vec<&ProviderInfo> = PROVIDERS.iter().filter(|p| p.key_account.is_some()).collect();
        let vendors: Vec<&str> = keyed.iter().map(|p| p.vendor).collect();
        let measured = picks.measured_safe_order(&vendors);
        for vendor in &measured {
            if let Some(p) = keyed.iter().find(|p| p.vendor == *vendor)
                && let Some(acc) = p.key_account
                && key_saved(acc)
            {
                return (p.name.to_string(), Self::preselected_model(p.name, picks));
            }
        }
        if chatgpt_usable {
            let p = provider_by_name(CHATGPT_PROVIDER_NAME);
            return (p.name.to_string(), p.default_model.to_string());
        }
        for p in &keyed {
            if measured.contains(&p.vendor) {
                continue;
            }
            let m = Self::preselected_model(p.name, picks);
            if let Some(acc) = p.key_account
                && key_saved(acc)
                && !picks.unsafe_model(&m)
            {
                return (p.name.to_string(), m);
            }
        }
        if let Some(vis) = Self::vision_model(ollama_models) {
            return ("Local".into(), vis);
        }
        let demo = provider_by_name("Demo");
        (demo.name.to_string(), demo.default_model.to_string())
    }

    pub fn provider_after_saving_key(current: &str, account: &str) -> Option<&'static str> {
        if !provider_by_name(current).scripted() {
            return None;
        }
        PROVIDERS
            .iter()
            .find(|p| p.key_account == Some(account))
            .map(|p| p.name)
    }
}
