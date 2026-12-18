//! Task history store (200-cap + 6-clock telemetry + TSV export).

use std::path::PathBuf;

use voxis_client_core::protocol::{ClockReport, TaskUpdated};
use serde_json::{Map, Value, json};

use super::{default_profile_dir, to_pretty_json, write_atomic_private};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepStatus {
    Done,
    Active,
    Waiting,
    Todo,
    Failed,
}

impl StepStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            StepStatus::Done => "done",
            StepStatus::Active => "active",
            StepStatus::Waiting => "waiting",
            StepStatus::Todo => "todo",
            StepStatus::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "active" => StepStatus::Active,
            "waiting" => StepStatus::Waiting,
            "todo" => StepStatus::Todo,
            "failed" => StepStatus::Failed,
            _ => StepStatus::Done,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StepRecord {
    pub id: String,
    pub line: String,
    pub text: String,
    pub status: StepStatus,
    pub ok: bool,
    pub via: String,
    /// Six clocks in milliseconds: See, Send, Think, Act, App, Check.
    pub see_ms: Option<f64>,
    pub send_ms: Option<f64>,
    pub think_ms: Option<f64>,
    pub act_ms: Option<f64>,
    pub app_ms: Option<f64>,
    pub check_ms: Option<f64>,
    pub waited_ms: Option<f64>,
}

impl StepRecord {
    pub fn new(id: impl Into<String>, line: impl Into<String>, text: impl Into<String>, status: StepStatus) -> Self {
        StepRecord {
            id: id.into(),
            line: line.into(),
            text: text.into(),
            status,
            ok: status != StepStatus::Failed,
            via: String::new(),
            see_ms: None,
            send_ms: None,
            think_ms: None,
            act_ms: None,
            app_ms: None,
            check_ms: None,
            waited_ms: None,
        }
    }

    pub fn apply_clock_report(&mut self, r: &ClockReport) {
        self.see_ms = r.obs;
        self.send_ms = r.net;
        self.think_ms = r.inf;
        self.act_ms = r.line;
        self.app_ms = r.app.or(r.disp);
        self.check_ms = r.fb;
    }

    pub fn clock_values(&self) -> [f64; 6] {
        [
            self.see_ms.unwrap_or(0.0),
            self.send_ms.unwrap_or(0.0),
            self.think_ms.unwrap_or(0.0),
            self.act_ms.unwrap_or(0.0),
            self.app_ms.unwrap_or(0.0),
            self.check_ms.unwrap_or(0.0),
        ]
    }

    pub fn total_ms(&self) -> f64 {
        [
            self.see_ms,
            self.send_ms,
            self.think_ms,
            self.act_ms,
            self.app_ms,
            self.check_ms,
        ]
        .into_iter()
        .flatten()
        .sum()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskRecord {
    pub id: String,
    pub run: Option<String>,
    pub title: String,
    pub state: String, // active | queued | done | stopped
    pub started_ms: i64,
    pub ended_ms: Option<i64>,
    pub mode: String,
    pub notes: Vec<String>,
    pub steps: Vec<StepRecord>,
}

impl TaskRecord {
    pub fn duration_secs(&self, now_ms: i64) -> f64 {
        let end = self.ended_ms.unwrap_or(now_ms);
        ((end - self.started_ms).max(0) as f64) / 1000.0
    }

    pub fn landed(&self) -> bool {
        self.state == "done"
    }

    pub fn to_tsv(&self) -> String {
        self.steps
            .iter()
            .map(|s| format!("{}\t{:.2} s", s.line, s.total_ms() / 1000.0))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, Clone, Default)]
pub struct HistoryStore {
    pub tasks: Vec<TaskRecord>,
    pub enabled: bool,
    pub path: PathBuf,
    dirty: bool,
}

impl HistoryStore {
    pub const MAX_FINISHED: usize = 200;

    pub fn new(path: PathBuf) -> Self {
        let mut s = HistoryStore {
            tasks: Vec::new(),
            enabled: true,
            path,
            dirty: false,
        };
        s.load();
        s
    }

    pub fn dirty(&self) -> bool {
        self.dirty
    }

    pub fn save_if_dirty(&mut self) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        self.save()?;
        self.dirty = false;
        Ok(())
    }

    pub fn default_path() -> PathBuf {
        default_profile_dir().join("history.json")
    }

    pub fn load(&mut self) {
        let Ok(raw) = std::fs::read_to_string(&self.path) else {
            return;
        };
        if let Ok(tasks) = Self::parse_json(&raw) {
            self.tasks = tasks;
        }
    }

    pub fn save(&self) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        write_atomic_private(&self.path, &Self::to_json_string(&self.tasks), true)
    }

    pub fn clear(&mut self) -> Result<(), String> {
        self.tasks.clear();
        self.dirty = false;
        if self.path.exists() {
            std::fs::remove_file(&self.path).map_err(|e| format!("history clear: {e}"))?;
        }
        Ok(())
    }

    pub fn update_task(&mut self, t: &TaskUpdated, session: Option<&str>, mode: &str, now_ms: i64) {
        let task_id_raw = t.task_id.to_string();
        let task_id_str = task_id_raw.trim_matches('"');
        let key = format!("{}/{task_id_str}", session.unwrap_or(""));
        if let Some(existing) = self.tasks.iter_mut().find(|r| r.run.as_deref() == Some(&key)) {
            let notes_changed = t.notes.as_ref().is_some_and(|n| *n != existing.notes);
            let will_set_end = (t.state == "done" || t.state == "stopped") && existing.ended_ms.is_none();
            let changed = existing.state != t.state || existing.title != t.title || notes_changed || will_set_end;
            if !changed {
                if t.state != "active" && self.dirty {
                    let _ = self.save_if_dirty();
                }
                return;
            }
            existing.state = t.state.clone();
            existing.title = t.title.clone();
            if let Some(notes) = &t.notes {
                existing.notes = notes.clone();
            }
            if will_set_end {
                existing.ended_ms = Some(now_ms);
            }
        } else {
            let ended_ms = (t.state == "done" || t.state == "stopped").then_some(now_ms);
            let id = format!("task_{}_{}", now_ms, self.tasks.len() + 1);
            self.tasks.insert(
                0,
                TaskRecord {
                    id,
                    run: Some(key),
                    title: t.title.clone(),
                    state: t.state.clone(),
                    started_ms: now_ms,
                    ended_ms,
                    mode: mode.to_string(),
                    notes: t.notes.clone().unwrap_or_default(),
                    steps: Vec::new(),
                },
            );
        }
        self.retain_cap(session);
        self.dirty = true;
        if self.save().is_ok() {
            self.dirty = false;
        }
    }

    pub fn retain_cap(&mut self, current_session: Option<&str>) {
        let prefix = format!("{}/", current_session.unwrap_or(""));
        let mut kept = 0usize;
        self.tasks.retain(|task| {
            let active_in_session = (task.state == "active" || task.state == "queued")
                && task.run.as_deref().is_some_and(|r| r.starts_with(&prefix));
            if active_in_session {
                return true;
            }
            kept += 1;
            kept <= Self::MAX_FINISHED
        });
    }

    pub fn record_step(&mut self, step: StepRecord, session: Option<&str>) {
        let prefix = format!("{}/", session.unwrap_or(""));
        let Some(task) = self
            .tasks
            .iter_mut()
            .find(|t| t.state == "active" && t.run.as_deref().is_some_and(|r| r.starts_with(&prefix)))
        else {
            return;
        };
        if let Some(existing) = task.steps.iter_mut().find(|s| s.id == step.id) {
            if *existing == step {
                return;
            }
            *existing = step;
        } else {
            task.steps.push(step);
        }
        // Coalesce active step writes; flush immediately on terminal transition or save_if_dirty().
        self.dirty = true;
    }

    pub fn apply_clock(&mut self, report: &ClockReport, session: Option<&str>) {
        let prefix = format!("{}/", session.unwrap_or(""));
        for task in &mut self.tasks {
            if task.run.as_deref().is_some_and(|r| r.starts_with(&prefix))
                && let Some(step) = task.steps.iter_mut().find(|s| s.id == report.cmd_id)
            {
                let before = (
                    step.see_ms,
                    step.send_ms,
                    step.think_ms,
                    step.act_ms,
                    step.app_ms,
                    step.check_ms,
                );
                step.apply_clock_report(report);
                let after = (
                    step.see_ms,
                    step.send_ms,
                    step.think_ms,
                    step.act_ms,
                    step.app_ms,
                    step.check_ms,
                );
                if before == after {
                    return;
                }
                self.dirty = true;
                if task.state != "active" && self.save().is_ok() {
                    self.dirty = false;
                }
                return;
            }
        }
    }

    pub fn filter<'a>(&'a self, query: &str) -> Vec<&'a TaskRecord> {
        let term = query.trim().to_ascii_lowercase();
        if term.is_empty() {
            self.tasks.iter().collect()
        } else {
            self.tasks
                .iter()
                .filter(|t| t.title.to_ascii_lowercase().contains(&term))
                .collect()
        }
    }

    pub fn to_json_string(tasks: &[TaskRecord]) -> String {
        let json_tasks: Vec<Value> = tasks
            .iter()
            .map(|t| {
                let mut m = Map::new();
                m.insert("id".into(), json!(t.id));
                if let Some(r) = &t.run {
                    m.insert("run".into(), json!(r));
                }
                m.insert("title".into(), json!(t.title));
                m.insert("state".into(), json!(t.state));
                m.insert("started_ms".into(), json!(t.started_ms));
                if let Some(e) = t.ended_ms {
                    m.insert("ended_ms".into(), json!(e));
                }
                m.insert("mode".into(), json!(t.mode));
                m.insert("notes".into(), json!(t.notes));
                let steps: Vec<Value> = t
                    .steps
                    .iter()
                    .map(|s| {
                        let mut sm = Map::new();
                        sm.insert("id".into(), json!(s.id));
                        sm.insert("line".into(), json!(s.line));
                        sm.insert("text".into(), json!(s.text));
                        sm.insert("status".into(), json!(s.status.as_str()));
                        sm.insert("ok".into(), json!(s.ok));
                        sm.insert("via".into(), json!(s.via));
                        if let Some(v) = s.see_ms {
                            sm.insert("see".into(), json!(v));
                        }
                        if let Some(v) = s.send_ms {
                            sm.insert("send".into(), json!(v));
                        }
                        if let Some(v) = s.think_ms {
                            sm.insert("think".into(), json!(v));
                        }
                        if let Some(v) = s.act_ms {
                            sm.insert("act".into(), json!(v));
                        }
                        if let Some(v) = s.app_ms {
                            sm.insert("app".into(), json!(v));
                        }
                        if let Some(v) = s.check_ms {
                            sm.insert("check".into(), json!(v));
                        }
                        if let Some(v) = s.waited_ms {
                            sm.insert("waited_ms".into(), json!(v));
                        }
                        Value::Object(sm)
                    })
                    .collect();
                m.insert("steps".into(), Value::Array(steps));
                Value::Object(m)
            })
            .collect();
        to_pretty_json(&json!({ "version": 1, "tasks": json_tasks }))
    }

    pub fn parse_json(raw: &str) -> Result<Vec<TaskRecord>, String> {
        let v: Value = serde_json::from_str(raw).map_err(|e| format!("invalid history JSON: {e}"))?;
        let arr = v.get("tasks").and_then(Value::as_array).ok_or("missing tasks array")?;
        let as_f64 = |j: Option<&Value>| j.and_then(Value::as_f64);
        let as_i64 =
            |j: Option<&Value>| -> Option<i64> { j.and_then(|x| x.as_i64().or_else(|| x.as_f64().map(|f| f as i64))) };
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let steps = item
                .get("steps")
                .and_then(Value::as_array)
                .map(|sarr| {
                    sarr.iter()
                        .map(|sj| StepRecord {
                            id: sj.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                            line: sj.get("line").and_then(Value::as_str).unwrap_or("").to_string(),
                            text: sj.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
                            status: StepStatus::parse(sj.get("status").and_then(Value::as_str).unwrap_or("done")),
                            ok: sj.get("ok").and_then(Value::as_bool).unwrap_or(true),
                            via: sj.get("via").and_then(Value::as_str).unwrap_or("").to_string(),
                            see_ms: as_f64(sj.get("see")),
                            send_ms: as_f64(sj.get("send")),
                            think_ms: as_f64(sj.get("think")),
                            act_ms: as_f64(sj.get("act")),
                            app_ms: as_f64(sj.get("app")),
                            check_ms: as_f64(sj.get("check")),
                            waited_ms: as_f64(sj.get("waited_ms")),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let notes = item
                .get("notes")
                .and_then(Value::as_array)
                .map(|narr| narr.iter().filter_map(|n| n.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            out.push(TaskRecord {
                id: item.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                run: item.get("run").and_then(Value::as_str).map(str::to_string),
                title: item.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                state: item.get("state").and_then(Value::as_str).unwrap_or("done").to_string(),
                started_ms: as_i64(item.get("started_ms")).unwrap_or(0),
                ended_ms: as_i64(item.get("ended_ms")),
                mode: item
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("dry-run")
                    .to_string(),
                notes,
                steps,
            });
        }
        Ok(out)
    }
}

pub fn day_bucket(started_ms: i64, now_ms: i64) -> &'static str {
    let day_ms = 86_400_000i64;
    let d_now = now_ms.div_euclid(day_ms);
    let d_then = started_ms.div_euclid(day_ms);
    match d_now - d_then {
        0 => "Today",
        1 => "Yesterday",
        _ => "Earlier",
    }
}

pub fn format_duration(secs: f64) -> String {
    if secs < 10.0 {
        format!("{secs:.1}s")
    } else if secs < 60.0 {
        format!("{secs:.0}s")
    } else if secs < 3600.0 {
        format!("{:.0}m", secs / 60.0)
    } else {
        format!("{:.0}h", secs / 3600.0)
    }
}
