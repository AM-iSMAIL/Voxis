//! Windows readiness probe, `%LOCALAPPDATA%\Voxis\readiness.json` persistence,
//! and `voxis-windows doctor` diagnostic report.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use voxis_client_core::backend::Capture;
use windows::Graphics::Capture::GraphicsCaptureSession;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::PCWSTR;

use super::{audio, capture, creds};
use crate::brain;
use crate::frame;
use crate::readiness_core::{MicConsent, READINESS_SCHEMA_VERSION, ReadinessStatus, eval_mic_consent};

const CONSENT_GLOBAL_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
const CONSENT_NON_PACKAGED_KEY: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone\NonPackaged";
const POLICY_APP_PRIVACY_KEY: &str = r"SOFTWARE\Policies\Microsoft\Windows\AppPrivacy";

const PROVIDER_KEYS: [(&str, &str); 6] = [
    ("OPENAI_API_KEY", "openai"),
    ("ANTHROPIC_API_KEY", "anthropic"),
    ("GEMINI_API_KEY", "gemini"),
    ("OPENROUTER_API_KEY", "openrouter"),
    ("DEEPSEEK_API_KEY", "deepseek"),
    ("VOXIS_API_KEY", "custom"),
];

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn reg_read_string(hive: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w = to_wide(subkey);
    let val_w = to_wide(value_name);
    let mut size_bytes = 0u32;
    // SAFETY: query required buffer size for a registry REG_SZ value.
    let status = unsafe {
        RegGetValueW(
            hive,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size_bytes),
        )
    };
    if status.is_err() || size_bytes < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size_bytes as usize).div_ceil(2)];
    // SAFETY: buf holds size_bytes bytes for RegGetValueW.
    let status = unsafe {
        RegGetValueW(
            hive,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size_bytes),
        )
    };
    if status.is_err() {
        return None;
    }
    let units = (size_bytes as usize) / 2;
    let slice = &buf[..units.min(buf.len())];
    let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    Some(String::from_utf16_lossy(&slice[..len]))
}

fn reg_read_dword(hive: HKEY, subkey: &str, value_name: &str) -> Option<u32> {
    let subkey_w = to_wide(subkey);
    let val_w = to_wide(value_name);
    let mut out = 0u32;
    let mut size_bytes = size_of::<u32>() as u32;
    // SAFETY: out is a u32 sized by size_bytes.
    let status = unsafe {
        RegGetValueW(
            hive,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut out as *mut u32).cast()),
            Some(&mut size_bytes),
        )
    };
    status.is_ok().then_some(out)
}

pub fn local_app_data_dir() -> Option<PathBuf> {
    if let Some(val) = std::env::var_os("LOCALAPPDATA")
        && !val.is_empty()
    {
        return Some(PathBuf::from(val));
    }
    // SAFETY: SHGetKnownFolderPath allocates PWSTR freed via CoTaskMemFree.
    unsafe {
        let raw = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None).ok()?;
        let s = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0.cast()));
        s.map(PathBuf::from)
    }
}

pub fn profile_dir() -> Option<PathBuf> {
    Some(local_app_data_dir()?.join("Voxis"))
}

pub fn readiness_path() -> Option<PathBuf> {
    Some(profile_dir()?.join("readiness.json"))
}

pub fn is_elevated() -> bool {
    let mut tok = HANDLE::default();
    // SAFETY: GetCurrentProcess is a pseudo-handle; tok is closed before returning.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok) }.is_err() {
        return false;
    }
    let mut elev = TOKEN_ELEVATION::default();
    let mut ret_len = 0u32;
    // SAFETY: valid token handle and sized TOKEN_ELEVATION buffer.
    let ok = unsafe {
        GetTokenInformation(
            tok,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
    }
    .is_ok();
    // SAFETY: tok came from OpenProcessToken.
    unsafe {
        let _ = CloseHandle(tok);
    }
    ok && elev.TokenIsElevated != 0
}

pub fn mic_consent() -> MicConsent {
    let global = reg_read_string(HKEY_CURRENT_USER, CONSENT_GLOBAL_KEY, "Value");
    let non_packaged = reg_read_string(HKEY_CURRENT_USER, CONSENT_NON_PACKAGED_KEY, "Value");
    let policy = reg_read_dword(HKEY_LOCAL_MACHINE, POLICY_APP_PRIVACY_KEY, "LetAppsAccessMicrophone");
    eval_mic_consent(global.as_deref(), non_packaged.as_deref(), policy)
}

pub fn check_capture_status() -> (bool, String) {
    let mut session = 0u32;
    // SAFETY: out pointer for current process session id.
    let session = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }
        .ok()
        .map(|_| session);
    let supported =
        GraphicsCaptureSession::IsSupported().map_err(|e| format!("{} ({:#010x})", e.message(), e.code().0));
    match frame::capture_unavailable(session, supported) {
        None => (true, "available".into()),
        Some(why) => (false, why),
    }
}

pub fn check_model_key() -> (String, String) {
    for (env_name, provider) in PROVIDER_KEYS {
        if let Ok(Some(v)) = creds::get(env_name)
            && !v.trim().is_empty()
        {
            return ("saved".into(), provider.into());
        }
    }
    for (env_name, provider) in PROVIDER_KEYS {
        if let Ok(v) = std::env::var(env_name)
            && !v.trim().is_empty()
        {
            return ("env".into(), provider.into());
        }
    }
    ("missing".into(), String::new())
}

fn utc_timestamp_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil_from_days algorithm (UTC Gregorian calendar).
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

pub fn check_readiness() -> ReadinessStatus {
    let exe = std::env::current_exe().unwrap_or_default();
    let (capture_available, capture_status) = check_capture_status();
    let elevated = is_elevated();
    let microphone = mic_consent();
    let mic_devices = audio::list_capture_devices();
    let (model_key, provider) = check_model_key();
    let problems =
        ReadinessStatus::compute_problems(capture_available, microphone, !mic_devices.is_empty(), &model_key);

    ReadinessStatus {
        version: READINESS_SCHEMA_VERSION,
        checked_at: utc_timestamp_now(),
        app_path: exe.to_string_lossy().into_owned(),
        capture_available,
        capture_status,
        is_elevated: elevated,
        microphone,
        mic_devices,
        model_key,
        provider,
        problems,
    }
}

pub fn save_readiness(status: &ReadinessStatus) -> Result<PathBuf, String> {
    let path = readiness_path().ok_or_else(|| "readiness: cannot resolve %LOCALAPPDATA%".to_string())?;
    crate::ui::store::write_atomic_private(&path, &status.to_json_string(), false)?;
    Ok(path)
}

pub fn load_readiness() -> Option<ReadinessStatus> {
    let path = readiness_path()?;
    let raw = std::fs::read_to_string(path).ok()?;
    ReadinessStatus::from_json_str(&raw).ok()
}

pub fn format_doctor_report() -> (ReadinessStatus, String) {
    let status = check_readiness();
    let saved = save_readiness(&status);
    let exe = std::env::current_exe().unwrap_or_default();
    let bundled = brain::bundled_python(&exe);
    let env_python = std::env::var_os("VOXIS_PYTHON").map(PathBuf::from);
    let cred_keys = creds::list_keys().unwrap_or_default();

    let mut out = String::new();
    out.push_str("Voxis Windows Doctor\n");
    out.push_str(&format!("app: {}\n", status.app_path));
    out.push_str(&format!("checked_at: {}\n", status.checked_at));
    match saved {
        Ok(p) => out.push_str(&format!("readiness_file: {}\n", p.display())),
        Err(e) => out.push_str(&format!("readiness_file: error ({e})\n")),
    }
    out.push_str(&format!(
        "elevation: {}\n",
        if status.is_elevated {
            "elevated (Administrator)"
        } else {
            "standard user"
        }
    ));
    out.push_str(&format!(
        "capture: {} ({})\n",
        if status.capture_available { "ok" } else { "unavailable" },
        status.capture_status
    ));

    match capture::WinCapture::new(None) {
        Ok(cap) => {
            let displays = cap.displays();
            out.push_str(&format!("displays: {}\n", displays.len()));
            for d in displays {
                out.push_str(&format!(
                    "  display {}: {}x{} at ({}, {})\n",
                    d.id, d.width_pt, d.height_pt, d.origin[0], d.origin[1]
                ));
            }
        }
        Err(e) => {
            out.push_str(&format!("displays: unavailable ({e})\n"));
        }
    }

    out.push_str(&format!("microphone_consent: {}\n", status.microphone.as_str()));
    if status.mic_devices.is_empty() {
        out.push_str("mic_devices: none\n");
    } else {
        out.push_str(&format!("mic_devices: {}\n", status.mic_devices.len()));
        for dev in &status.mic_devices {
            out.push_str(&format!("  - {dev}\n"));
        }
    }

    out.push_str(&format!(
        "model_key: {} (provider: {})\n",
        status.model_key,
        if status.provider.is_empty() {
            "none"
        } else {
            &status.provider
        }
    ));
    if cred_keys.is_empty() {
        out.push_str("credential_manager_keys: none\n");
    } else {
        out.push_str(&format!("credential_manager_keys: {}\n", cred_keys.join(", ")));
    }
    out.push_str(&format!(
        "bundled_brain_python: {}\n",
        bundled
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "none (not an MSI install)".into())
    ));
    if let Some(py) = env_python {
        out.push_str(&format!("VOXIS_PYTHON: {}\n", py.display()));
    }
    out.push_str(&format!(
        "problems: {}\n",
        if status.problems.is_empty() {
            "none".into()
        } else {
            status.problems.join(", ")
        }
    ));
    (status, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readiness_probe_and_doctor_format_cleanly() {
        let status = check_readiness();
        assert_eq!(status.version, READINESS_SCHEMA_VERSION);
        assert!(status.checked_at.ends_with('Z'));
        let (_st, report) = format_doctor_report();
        assert!(report.contains("Voxis Windows Doctor"));
        assert!(report.contains("elevation:"));
        assert!(report.contains("capture:"));
        assert!(report.contains("microphone_consent:"));
        assert!(report.contains("model_key:"));
        assert!(report.contains("bundled_brain_python:"));
    }
}
