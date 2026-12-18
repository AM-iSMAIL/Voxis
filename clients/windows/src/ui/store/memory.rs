//! User preference and recent-task memory store (`~/.voxis/memory.json`).

use std::path::PathBuf;

use voxis_client_core::protocol::TaskUpdated;
use serde_json::{Map, Value, json};

use super::{to_pretty_json, utc_now_iso, write_atomic_private};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEntry {
    pub text: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemoryContents {
    pub version: u32,
    pub tasks: Vec<MemoryEntry>,
    pub preferences: Vec<MemoryEntry>,
}

impl MemoryContents {
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.preferences.is_empty()
    }
}

pub struct MemoryStore {
    pub directory: PathBuf,
    pub contents: MemoryContents,
}

impl MemoryStore {
    pub const MAX_TASKS: usize = 12;
    pub const MAX_PREFERENCES: usize = 12;
    pub const MAX_ENTRY_CHARS: usize = 200;
    pub const MAX_CONTEXT_CHARS: usize = 1_500;

    pub fn new(directory: PathBuf) -> Self {
        let mut store = MemoryStore {
            directory,
            contents: MemoryContents {
                version: 1,
                ..Default::default()
            },
        };
        store.contents = store.load();
        store
    }

    pub fn url(&self) -> PathBuf {
        self.directory.join("memory.json")
    }

    pub fn load(&self) -> MemoryContents {
        let Ok(raw) = std::fs::read_to_string(self.url()) else {
            return MemoryContents {
                version: 1,
                ..Default::default()
            };
        };
        Self::parse_json(&raw).unwrap_or(MemoryContents {
            version: 1,
            ..Default::default()
        })
    }

    pub fn parse_json(raw: &str) -> Result<MemoryContents, String> {
        let v: Value = serde_json::from_str(raw).map_err(|e| format!("invalid memory JSON: {e}"))?;
        let read_entries = |key: &str| -> Vec<MemoryEntry> {
            v.get(key)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let text = item.get("text")?.as_str()?.to_string();
                            let at = item.get("at").and_then(Value::as_str).unwrap_or("").to_string();
                            Some(MemoryEntry { text, at })
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(MemoryContents {
            version: v.get("version").and_then(Value::as_u64).unwrap_or(1) as u32,
            tasks: read_entries("tasks"),
            preferences: read_entries("preferences"),
        })
    }

    pub fn to_json_string(&self) -> String {
        let enc_list = |list: &[MemoryEntry]| -> Value {
            Value::Array(list.iter().map(|e| json!({"at": e.at, "text": e.text})).collect())
        };
        let mut m = Map::new();
        m.insert("preferences".into(), enc_list(&self.contents.preferences));
        m.insert("tasks".into(), enc_list(&self.contents.tasks));
        m.insert("version".into(), json!(self.contents.version.max(1)));
        to_pretty_json(&Value::Object(m))
    }

    pub fn record(&mut self, task: &str) {
        let Some(clean_task) = Self::clean(task) else {
            return;
        };
        let ts = utc_now_iso();
        self.contents
            .tasks
            .retain(|e| !e.text.eq_ignore_ascii_case(&clean_task));
        self.contents.tasks.insert(
            0,
            MemoryEntry {
                text: clean_task,
                at: ts.clone(),
            },
        );
        self.contents.tasks.truncate(Self::MAX_TASKS);

        if let Some(pref_raw) = Self::stated_preference(task)
            && let Some(clean_pref) = Self::clean(&pref_raw)
        {
            self.contents
                .preferences
                .retain(|e| !e.text.eq_ignore_ascii_case(&clean_pref));
            self.contents.preferences.insert(
                0,
                MemoryEntry {
                    text: clean_pref,
                    at: ts,
                },
            );
            self.contents.preferences.truncate(Self::MAX_PREFERENCES);
        }
        let _ = self.save();
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.contents = MemoryContents {
            version: 1,
            ..Default::default()
        };
        let p = self.url();
        if p.exists() {
            std::fs::remove_file(&p).map_err(|e| format!("memory clear: {e}"))?;
        }
        Ok(())
    }

    pub fn save(&self) -> Result<(), String> {
        write_atomic_private(&self.url(), &self.to_json_string(), true)
    }

    pub fn context(&self) -> String {
        Self::format_context(&self.contents)
    }

    pub fn format_context(c: &MemoryContents) -> String {
        if c.is_empty() {
            return String::new();
        }
        let mut lines = Vec::new();
        if !c.preferences.is_empty() {
            let prefs: Vec<&str> = c.preferences.iter().map(|e| e.text.as_str()).collect();
            lines.push(format!("Stated preferences: {}", prefs.join(" | ")));
        }
        if !c.tasks.is_empty() {
            let tasks: Vec<&str> = c.tasks.iter().map(|e| e.text.as_str()).collect();
            lines.push(format!("Recent tasks (newest first): {}", tasks.join(" | ")));
        }
        lines.join("\n").chars().take(Self::MAX_CONTEXT_CHARS).collect()
    }

    pub fn stated_preference(text: &str) -> Option<String> {
        let t = text.trim();
        let lower = t.to_ascii_lowercase();
        for p in ["remember that ", "remember: ", "remember "] {
            if lower.starts_with(p) {
                return Some(t[p.len()..].to_string());
            }
        }
        for p in [
            "i prefer ",
            "i always ",
            "i never ",
            "i like ",
            "i use ",
            "call me ",
            "always ",
            "never ",
            "my name is ",
        ] {
            if lower.starts_with(p) {
                return Some(t.to_string());
            }
        }
        None
    }

    pub fn clean(text: &str) -> Option<String> {
        let lower = text.to_ascii_lowercase();
        if ["password", "passcode", "api key", "secret", "token"]
            .iter()
            .any(|k| lower.contains(k))
        {
            return None;
        }
        let words: Vec<&str> = text.split_whitespace().filter(|w| !Self::looks_secret(w)).collect();
        let joined = words.join(" ");
        if joined.is_empty() {
            return None;
        }
        Some(joined.chars().take(Self::MAX_ENTRY_CHARS).collect())
    }

    fn looks_secret(w: &str) -> bool {
        let core = w.trim_matches(|c: char| c.is_ascii_punctuation());
        if core.chars().count() < 20 {
            return false;
        }
        let allowed = core
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+' | '='));
        allowed && core.chars().any(|c| c.is_ascii_digit()) && core.chars().any(|c| c.is_ascii_alphabetic())
    }
}

pub fn should_remember_task(t: &TaskUpdated, memory_on: bool, first_run: bool) -> bool {
    let started_by_user = t.origin.as_deref().unwrap_or("user") == "user";
    memory_on && !first_run && started_by_user && t.state == "active"
}
