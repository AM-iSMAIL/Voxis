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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoEntry {
    pub text: String,
    pub at: String,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MemoryContents {
    pub version: u32,
    pub tasks: Vec<MemoryEntry>,
    pub preferences: Vec<MemoryEntry>,
    pub notes: Vec<MemoryEntry>,
    pub todos: Vec<TodoEntry>,
}

impl MemoryContents {
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.preferences.is_empty() && self.notes.is_empty() && self.todos.is_empty()
    }
}

pub struct MemoryStore {
    pub directory: PathBuf,
    pub contents: MemoryContents,
}

impl MemoryStore {
    pub const MAX_TASKS: usize = 32;
    pub const MAX_PREFERENCES: usize = 32;
    pub const MAX_ENTRY_CHARS: usize = 240;
    pub const MAX_CONTEXT_CHARS: usize = 4_000;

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
        let todos = v
            .get("todos")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let text = item.get("text")?.as_str()?.to_string();
                        let at = item.get("at").and_then(Value::as_str).unwrap_or("").to_string();
                        let done = item.get("done").and_then(Value::as_bool).unwrap_or(false);
                        Some(TodoEntry { text, at, done })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(MemoryContents {
            version: v.get("version").and_then(Value::as_u64).unwrap_or(1) as u32,
            tasks: read_entries("tasks"),
            preferences: read_entries("preferences"),
            notes: read_entries("notes"),
            todos,
        })
    }

    pub fn to_json_string(&self) -> String {
        let enc_list = |list: &[MemoryEntry]| -> Value {
            Value::Array(list.iter().map(|e| json!({"at": e.at, "text": e.text})).collect())
        };
        let todos = Value::Array(
            self.contents
                .todos
                .iter()
                .map(|e| json!({"at": e.at, "done": e.done, "text": e.text}))
                .collect(),
        );
        let mut m = Map::new();
        m.insert("notes".into(), enc_list(&self.contents.notes));
        m.insert("preferences".into(), enc_list(&self.contents.preferences));
        m.insert("tasks".into(), enc_list(&self.contents.tasks));
        m.insert("todos".into(), todos);
        m.insert("version".into(), json!(self.contents.version.max(1)));
        to_pretty_json(&Value::Object(m))
    }

    pub fn record(&mut self, task: &str) {
        let Some(clean_task) = Self::clean(task) else {
            return;
        };
        // Reload latest file so writes from the Python brain are never overwritten by a stale cache.
        self.contents = self.load();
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
        if !c.notes.is_empty() {
            let notes: Vec<&str> = c.notes.iter().map(|e| e.text.as_str()).collect();
            lines.push(format!("Known context: {}", notes.join(" | ")));
        }
        let open_todos: Vec<&str> = c
            .todos
            .iter()
            .filter(|e| !e.done)
            .map(|e| e.text.as_str())
            .collect();
        if !open_todos.is_empty() {
            lines.push(format!("Open todos: {}", open_todos.join(" | ")));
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
        let low = core.to_ascii_lowercase();
        if ["nvapi-", "aiza", "sk-", "ghp_", "github_pat_", "akia"]
            .iter()
            .any(|p| low.starts_with(p))
        {
            return true;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_notes_and_open_todos_across_round_trip() {
        let raw = r#"{
            "version": 1,
            "preferences": [{"at": "2026-12-19T00:00:00Z", "text": "call me Ismail"}],
            "notes": [{"at": "2026-12-19T00:00:00Z", "text": "repo is AM-iSMAIL/Voxis"}],
            "todos": [
                {"at": "2026-12-19T00:00:00Z", "text": "open item", "done": false},
                {"at": "2026-12-19T00:00:00Z", "text": "finished item", "done": true}
            ],
            "tasks": []
        }"#;
        let parsed = MemoryStore::parse_json(raw).unwrap();
        assert_eq!(parsed.notes.len(), 1);
        assert_eq!(parsed.todos.len(), 2);
        let ctx = MemoryStore::format_context(&parsed);
        assert!(ctx.contains("call me Ismail"));
        assert!(ctx.contains("repo is AM-iSMAIL/Voxis"));
        assert!(ctx.contains("open item"));
        assert!(!ctx.contains("finished item"));
    }

    #[test]
    fn record_reloads_external_updates_and_redacts_short_prefixed_keys() {
        let dir = std::env::temp_dir().join(format!("voxis-mem-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = MemoryStore::new(dir.clone());
        let external = r#"{
            "version": 1,
            "preferences": [{"at": "2026-12-29T00:00:00Z", "text": "saved by python"}],
            "notes": [{"at": "2026-12-29T00:00:00Z", "text": "keep this note"}],
            "todos": [],
            "tasks": []
        }"#;
        std::fs::write(store.url(), external).unwrap();
        store.record("open notepad sk-short12345");
        let reloaded = store.load();
        assert_eq!(reloaded.preferences.len(), 1);
        assert_eq!(reloaded.preferences[0].text, "saved by python");
        assert_eq!(reloaded.notes.len(), 1);
        assert_eq!(reloaded.tasks[0].text, "open notepad");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
