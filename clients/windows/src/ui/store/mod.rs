//! Persistent stores, domain logic, disclosure consent, model picks,
//! memory store, history (200-cap + 6-clock TSV), onboarding state machine,
//! Launch at Login registry helper, KeyCheck, AgentCLI probe, and DiagnosticReport.

mod agents;
mod atomic;
mod disclosure;
mod history;
mod http_probe;
mod memory;
mod onboarding;
mod providers;
mod report;
mod settings;
mod speech;

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub use agents::*;
pub use atomic::*;
pub use disclosure::*;
pub use history::*;
pub use http_probe::*;
pub use memory::*;
pub use onboarding::*;
pub use providers::*;
pub use report::*;
pub use settings::*;
pub use speech::*;

pub const MODEL_PICKS_JSON: &str = include_str!("../../../../../src/voxis/model_picks.json");
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(windows)]
pub fn default_profile_dir() -> PathBuf {
    crate::win::readiness::profile_dir().unwrap_or_else(|| std::env::temp_dir().join("Voxis"))
}

#[cfg(not(windows))]
pub fn default_profile_dir() -> PathBuf {
    std::env::temp_dir().join("Voxis")
}

pub fn default_memory_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        return PathBuf::from(home).join(".voxis");
    }
    default_profile_dir().join("memory")
}

pub(crate) fn to_pretty_json(val: &serde_json::Value) -> String {
    let mut s = serde_json::to_string_pretty(val).unwrap_or_default();
    s.push('\n');
    s
}

pub fn utc_now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}
