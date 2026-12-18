//! On-device speech-to-text catalog, install tracking, and HKCU Launch at Login helper.

use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalSpeechModel {
    pub id: &'static str,
    pub name: &'static str,
    pub size: &'static str,
    pub note: &'static str,
    pub is_default: bool,
}

pub const LOCAL_SPEECH_MODELS: &[LocalSpeechModel] = &[
    LocalSpeechModel {
        id: "parakeet:v3",
        name: "Parakeet v3",
        size: "670 MB",
        note: "Recommended. Accurate and quick, 25 European languages.",
        is_default: true,
    },
    LocalSpeechModel {
        id: "canary:180m-flash",
        name: "Canary 180M Flash",
        size: "580 MB",
        note: "Fastest, but misses more words. English, French, German or Spanish.",
        is_default: false,
    },
    LocalSpeechModel {
        id: "whisper:small",
        name: "Whisper Small",
        size: "250 MB",
        note: "Smallest, 99 languages. Quick on CPU; weaker on single words.",
        is_default: false,
    },
    LocalSpeechModel {
        id: "whisper:turbo",
        name: "Whisper Turbo",
        size: "1.1 GB",
        note: "Accurate, 99 languages. Uses up to 4 GB of memory.",
        is_default: false,
    },
];

pub fn local_speech_model(id: &str) -> Option<&'static LocalSpeechModel> {
    LOCAL_SPEECH_MODELS.iter().find(|m| m.id == id)
}

#[derive(Debug, Clone, PartialEq)]
pub enum SpeechModelState {
    Checking,
    Unavailable,
    Missing,
    Ready,
    Downloading(f64),
    Failed(String),
}

impl SpeechModelState {
    pub fn parse_line(line: &str) -> Option<Self> {
        let mut parts = line.trim().splitn(2, ' ');
        match parts.next()? {
            "unavailable" => Some(SpeechModelState::Unavailable),
            "missing" => Some(SpeechModelState::Missing),
            "ready" => Some(SpeechModelState::Ready),
            "progress" => {
                let p = parts.next()?.parse::<f64>().ok()?;
                Some(SpeechModelState::Downloading(p.clamp(0.0, 1.0)))
            }
            "error" => Some(SpeechModelState::Failed(
                parts
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("The speech model could not be installed.")
                    .to_string(),
            )),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SpeechInstall {
    pub states: BTreeMap<String, SpeechModelState>,
    pub working: Option<String>,
    pub available: bool,
    pub needs_runtime: bool,
}

impl SpeechInstall {
    pub fn new() -> Self {
        SpeechInstall {
            states: BTreeMap::new(),
            working: None,
            available: true,
            needs_runtime: false,
        }
    }

    pub fn state(&self, id: &str) -> SpeechModelState {
        self.states.get(id).cloned().unwrap_or(SpeechModelState::Checking)
    }

    pub fn feed_status_line(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed == "unavailable" {
            self.available = false;
            return;
        }
        if trimmed == "needs-runtime" {
            self.needs_runtime = true;
            return;
        }
        let mut parts = trimmed.splitn(2, ' ');
        if let (Some(id), Some(st_str)) = (parts.next(), parts.next())
            && local_speech_model(id).is_some()
            && self.working.as_deref() != Some(id)
            && let Some(st) = SpeechModelState::parse_line(st_str)
        {
            self.available = true;
            self.states.insert(id.to_string(), st);
        }
    }

    pub fn begin(&mut self, id: &str) -> bool {
        if self.working.is_some()
            || local_speech_model(id).is_none()
            || self.states.get(id) == Some(&SpeechModelState::Ready)
        {
            return false;
        }
        self.working = Some(id.to_string());
        self.states.insert(id.to_string(), SpeechModelState::Downloading(0.0));
        true
    }

    pub fn feed_install_line(&mut self, line: &str) {
        let Some(id) = self.working.clone() else {
            return;
        };
        if let Some(st) = SpeechModelState::parse_line(line) {
            if let SpeechModelState::Downloading(p) = st
                && let Some(SpeechModelState::Downloading(prev)) = self.states.get(&id)
                && p < *prev
            {
                return;
            }
            self.states.insert(id, st);
        }
    }

    pub fn ended(&mut self) -> Option<String> {
        let id = self.working.take()?;
        match self.states.get(&id) {
            Some(SpeechModelState::Ready) => Some(id),
            Some(SpeechModelState::Failed(_)) => None,
            _ => {
                self.states
                    .insert(id, SpeechModelState::Failed("The download stopped. Try again.".into()));
                None
            }
        }
    }

    pub fn cancel(&mut self) {
        if let Some(id) = self.working.take() {
            self.states.insert(id, SpeechModelState::Missing);
        }
    }
}

pub struct LaunchAtLogin;

impl LaunchAtLogin {
    pub const RUN_SUBKEY: &'static str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    pub const VALUE_NAME: &'static str = "Voxis";

    #[cfg(windows)]
    pub fn is_on() -> bool {
        Self::is_on_in(Self::RUN_SUBKEY, Self::VALUE_NAME)
    }

    #[cfg(not(windows))]
    pub fn is_on() -> bool {
        false
    }

    #[cfg(windows)]
    pub fn set(enable: bool, exe_path: &Path) -> Result<(), String> {
        Self::set_in(Self::RUN_SUBKEY, Self::VALUE_NAME, exe_path, enable)
    }

    #[cfg(windows)]
    pub fn is_on_in(subkey: &str, value_name: &str) -> bool {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
        use windows::core::PCWSTR;
        let sub_w: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
        let val_w: Vec<u16> = value_name.encode_utf16().chain(Some(0)).collect();
        let mut bytes = 0u32;
        // SAFETY: querying registry size only.
        let ok = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub_w.as_ptr()),
                PCWSTR(val_w.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut bytes),
            )
        }
        .is_ok();
        ok && bytes >= 2
    }

    #[cfg(windows)]
    pub fn set_in(subkey: &str, value_name: &str, exe_path: &Path, enable: bool) -> Result<(), String> {
        use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
        use windows::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW,
            RegDeleteValueW, RegSetValueExW,
        };
        use windows::core::PCWSTR;

        let sub_w: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
        let val_w: Vec<u16> = value_name.encode_utf16().chain(Some(0)).collect();
        let mut hkey = HKEY::default();
        // SAFETY: opens/creates HKCU subkey and closes it below.
        unsafe {
            let status = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(sub_w.as_ptr()),
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            );
            if status.is_err() {
                return Err(format!("registry open failed: {:?}", status));
            }
            let res = if enable {
                let quoted = format!("\"{}\"", exe_path.display());
                let data_w: Vec<u16> = quoted.encode_utf16().chain(Some(0)).collect();
                let bytes = std::slice::from_raw_parts(data_w.as_ptr().cast::<u8>(), data_w.len() * 2);
                RegSetValueExW(hkey, PCWSTR(val_w.as_ptr()), None, REG_SZ, Some(bytes))
                    .ok()
                    .map_err(|e| format!("registry set failed: {e}"))
            } else {
                match RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr())) {
                    s if s.is_ok() || s == ERROR_FILE_NOT_FOUND => Ok(()),
                    s => Err(format!("registry delete failed: {s:?}")),
                }
            };
            let _ = RegCloseKey(hkey);
            res
        }
    }

    #[cfg(windows)]
    pub fn delete_key_in(subkey: &str) {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyW};
        use windows::core::PCWSTR;
        let sub_w: Vec<u16> = subkey.encode_utf16().chain(Some(0)).collect();
        // SAFETY: test cleanup on isolated HKCU test subkey.
        unsafe {
            let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(sub_w.as_ptr()));
        }
    }
}
