//! Scrubbed diagnostic summary export.

use super::{APP_VERSION, AppSettings, TaskRecord, now_epoch_ms};
use crate::readiness_core::ReadinessStatus;

pub struct DiagnosticReport;

impl DiagnosticReport {
    pub const CONTENTS_NOTE: &'static str = "Copies the app and Windows versions, mode, model name, which readiness checks pass, whether a key is saved, the last task's state, and error lines from the brain logs, for a GitHub issue. No keys, no request text and nothing seen on screen.";

    pub fn redact(text: &str, secrets: &[String], home: Option<&str>) -> String {
        let mut out = text.to_string();
        let mut sorted_secrets: Vec<&String> = secrets.iter().filter(|s| s.len() >= 8).collect();
        sorted_secrets.sort_by_key(|b| std::cmp::Reverse(b.len()));
        for s in sorted_secrets {
            out = out.replace(s.as_str(), "[redacted]");
        }
        if let Some(h) = home
            && !h.is_empty()
            && h != "/"
            && h != "\\"
        {
            out = out.replace(h, "~");
        }
        // Scrub sk-/gsk_/xai-/AIza/eyJ tokens & userinfo in URLs
        let mut tokens_out = Vec::new();
        for tok in out.split_whitespace() {
            let mut t = tok.to_string();
            if let Some(scheme) = t.find("://")
                && let Some(at) = t[scheme + 3..].rfind('@')
            {
                let cut = scheme + 3 + at;
                t = format!("{}{}{}", &t[..scheme + 3], "[redacted]", &t[cut..]);
            }
            for prefix in ["sk-", "gsk_", "xai-", "xoxb-", "xoxp-", "vck_", "AIza", "eyJ"] {
                if t.starts_with(prefix) && t.len() >= 12 {
                    t = "[redacted]".into();
                }
            }
            tokens_out.push(t);
        }
        tokens_out.join(" ")
    }

    pub fn allowed_log_line(line: &str) -> Option<String> {
        let trimmed = line.trim_end_matches('\r');
        if let Some(rest) = trimmed.strip_prefix("task ") {
            let parts: Vec<&str> = rest.splitn(2, ' ').collect();
            if parts.len() == 2 {
                let (id, state_and_msg) = (parts[0], parts[1]);
                let (state, msg) = state_and_msg.split_once(": ").unwrap_or((state_and_msg, ""));
                if state == "done" {
                    return Some(format!("task {id} done"));
                }
                let first = msg.split(": ").next().unwrap_or(msg).trim();
                return Some(if first.is_empty() {
                    format!("task {id} {state}")
                } else {
                    format!("task {id} {state}: {first}")
                });
            }
        }
        let prefixes = [
            "brain listening",
            "voxis ",
            "provider ",
            "push to talk:",
            "refused ",
            "Could not ",
            "WARNING",
            "ERROR",
            "error:",
            "warning:",
            "Traceback (most recent call last)",
        ];
        if prefixes.iter().any(|p| trimmed.starts_with(p)) {
            return Some(trimmed.to_string());
        }
        None
    }

    pub fn build(
        settings: &AppSettings,
        readiness: Option<&ReadinessStatus>,
        last_task: Option<&TaskRecord>,
        last_problem: Option<&str>,
        logs: &[(&str, &str)],
        secrets: &[String],
        home: Option<&str>,
    ) -> String {
        let mut out = vec![
            "Voxis report (no keys, no request text, no screen content)".to_string(),
            String::new(),
            format!("App: voxis-app/{APP_VERSION} (Windows)"),
        ];
        if let Some(r) = readiness {
            out.push(format!(
                "Windows readiness: capture={} ({}), elevated={}, mic={}, mic_devices={}",
                r.capture_available,
                r.capture_status,
                r.is_elevated,
                r.microphone.as_str(),
                r.mic_devices.len()
            ));
        }
        out.push(format!(
            "Mode: {}, capture: {}",
            settings.mode.as_str(),
            settings.capture_mode.as_str()
        ));
        out.push(format!(
            "Model: {} / {}",
            Self::redact(&settings.provider, secrets, home),
            Self::redact(&settings.model, secrets, home)
        ));
        out.push(format!("Brain: {}", Self::redact(&settings.brain_url, secrets, home)));
        if let Some(t) = last_task {
            out.push(format!(
                "Last task: {}, {} mode, {} steps, {:.1} s",
                t.state,
                t.mode,
                t.steps.len(),
                t.duration_secs(now_epoch_ms())
            ));
        }
        if let Some(prob) = last_problem {
            out.push(format!("Last problem: {}", Self::redact(prob, secrets, home)));
        }
        for (name, content) in logs {
            let mut kept = Vec::new();
            let mut left = 0usize;
            for line in content.lines() {
                if let Some(safe) = Self::allowed_log_line(line) {
                    kept.push(Self::redact(&safe, secrets, home));
                } else {
                    left += 1;
                }
            }
            if kept.len() > 200 {
                let extra = kept.len() - 200;
                left += extra;
                kept = kept.split_off(extra);
            }
            out.push(String::new());
            out.push(format!("--- {name}: {} lines kept, {left} left out ---", kept.len()));
            out.extend(kept);
        }
        out.join("\n") + "\n"
    }
}
