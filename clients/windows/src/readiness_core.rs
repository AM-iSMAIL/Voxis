//! OS-neutral readiness schema (`readiness.json`, version 1) and Windows
//! microphone privacy registry classification.

use serde_json::{Map, Value, json};

pub const READINESS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MicConsent {
    Allowed,
    Denied,
    NotAsked,
    Restricted,
}

impl MicConsent {
    pub fn as_str(self) -> &'static str {
        match self {
            MicConsent::Allowed => "allowed",
            MicConsent::Denied => "denied",
            MicConsent::NotAsked => "not-asked",
            MicConsent::Restricted => "restricted",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s {
            "allowed" => MicConsent::Allowed,
            "denied" => MicConsent::Denied,
            "restricted" => MicConsent::Restricted,
            _ => MicConsent::NotAsked,
        }
    }
}

/// Evaluate Windows CapabilityAccessManager registry values:
/// - `policy_let_apps_mic`: `HKLM\SOFTWARE\Policies\Microsoft\Windows\AppPrivacy\LetAppsAccessMicrophone`
///   (`2` = ForceDeny -> `Restricted`)
/// - `global_value`: `HKCU\...\ConsentStore\microphone\Value` (`"Allow"` / `"Deny"`)
/// - `non_packaged_value`: `HKCU\...\ConsentStore\microphone\NonPackaged\Value` (`"Allow"` / `"Deny"`)
pub fn eval_mic_consent(
    global_value: Option<&str>,
    non_packaged_value: Option<&str>,
    policy_let_apps_mic: Option<u32>,
) -> MicConsent {
    if policy_let_apps_mic == Some(2) {
        return MicConsent::Restricted;
    }
    if global_value.is_some_and(|v| v.trim().eq_ignore_ascii_case("Deny")) {
        return MicConsent::Denied;
    }
    if non_packaged_value.is_some_and(|v| v.trim().eq_ignore_ascii_case("Deny")) {
        return MicConsent::Denied;
    }
    if global_value.is_some_and(|v| v.trim().eq_ignore_ascii_case("Allow")) {
        return MicConsent::Allowed;
    }
    MicConsent::NotAsked
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadinessStatus {
    pub version: u32,
    pub checked_at: String,
    pub app_path: String,
    pub capture_available: bool,
    pub capture_status: String,
    pub is_elevated: bool,
    pub microphone: MicConsent,
    pub mic_devices: Vec<String>,
    pub model_key: String,
    pub provider: String,
    pub problems: Vec<String>,
}

impl ReadinessStatus {
    pub fn compute_problems(
        capture_available: bool,
        microphone: MicConsent,
        has_mic_device: bool,
        model_key: &str,
    ) -> Vec<String> {
        let mut problems = Vec::new();
        if !capture_available {
            problems.push("screen-capture".to_string());
        }
        match microphone {
            MicConsent::Denied | MicConsent::Restricted => problems.push("microphone".to_string()),
            MicConsent::Allowed | MicConsent::NotAsked => {
                if !has_mic_device {
                    problems.push("microphone-device".to_string());
                }
            }
        }
        if model_key == "missing" {
            problems.push("model-key".to_string());
        }
        problems
    }

    pub fn to_json_string(&self) -> String {
        let mut map = Map::new();
        map.insert("version".into(), json!(self.version));
        map.insert("checked_at".into(), json!(self.checked_at));
        map.insert("app_path".into(), json!(self.app_path));
        map.insert("capture_available".into(), json!(self.capture_available));
        map.insert("capture_status".into(), json!(self.capture_status));
        map.insert("is_elevated".into(), json!(self.is_elevated));
        map.insert("microphone".into(), json!(self.microphone.as_str()));
        map.insert("mic_devices".into(), json!(self.mic_devices));
        map.insert("model_key".into(), json!(self.model_key));
        map.insert("provider".into(), json!(self.provider));
        map.insert("problems".into(), json!(self.problems));
        let mut out = serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_default();
        out.push('\n');
        out
    }

    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let val: Value = serde_json::from_str(text).map_err(|e| format!("invalid readiness JSON: {e}"))?;
        let version = val
            .get("version")
            .and_then(Value::as_u64)
            .ok_or("missing readiness version")? as u32;
        if version != READINESS_SCHEMA_VERSION {
            return Err(format!("unsupported readiness schema {version}"));
        }
        let get_str = |k: &str| {
            val.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let get_str_arr = |k: &str| -> Vec<String> {
            val.get(k)
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(|i| i.as_str().map(str::to_string)).collect())
                .unwrap_or_default()
        };
        Ok(ReadinessStatus {
            version,
            checked_at: get_str("checked_at"),
            app_path: get_str("app_path"),
            capture_available: val.get("capture_available").and_then(Value::as_bool).unwrap_or(false),
            capture_status: get_str("capture_status"),
            is_elevated: val.get("is_elevated").and_then(Value::as_bool).unwrap_or(false),
            microphone: MicConsent::from_str(&get_str("microphone")),
            mic_devices: get_str_arr("mic_devices"),
            model_key: get_str("model_key"),
            provider: get_str("provider"),
            problems: get_str_arr("problems"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_windows_mic_consent_registry_states() {
        assert_eq!(eval_mic_consent(Some("Allow"), Some("Allow"), None), MicConsent::Allowed);
        assert_eq!(eval_mic_consent(Some("Deny"), Some("Allow"), None), MicConsent::Denied);
        assert_eq!(eval_mic_consent(Some("Allow"), Some("Deny"), None), MicConsent::Denied);
        assert_eq!(eval_mic_consent(Some("Allow"), Some("Allow"), Some(2)), MicConsent::Restricted);
        assert_eq!(eval_mic_consent(None, None, None), MicConsent::NotAsked);
    }

    #[test]
    fn readiness_status_round_trips_json() {
        let status = ReadinessStatus {
            version: 1,
            checked_at: "2026-12-17T19:00:00Z".into(),
            app_path: r"C:\Program Files\Voxis\bin\voxis-windows.exe".into(),
            capture_available: true,
            capture_status: "available".into(),
            is_elevated: false,
            microphone: MicConsent::Allowed,
            mic_devices: vec!["Microphone Array".into()],
            model_key: "saved".into(),
            provider: "openai".into(),
            problems: ReadinessStatus::compute_problems(true, MicConsent::Allowed, true, "saved"),
        };
        let encoded = status.to_json_string();
        let decoded = ReadinessStatus::from_json_str(&encoded).unwrap();
        assert_eq!(decoded, status);
        assert!(decoded.problems.is_empty());
    }
}
