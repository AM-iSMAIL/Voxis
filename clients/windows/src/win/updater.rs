//! Windows updater integration: drives `python -I -m voxis.cli update`,
//! verifies SHA-256 and Windows Authenticode (`WinVerifyTrust`) unconditionally,
//! and stages verified MSI installers into an owner-private directory.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;

use windows::Win32::Foundation::HWND;
use windows::Win32::Security::Cryptography::{CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW};
use windows::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CHOICE_FILE,
    WTD_REVOKE_WHOLECHAIN, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvCertFromChain,
    WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
};
use windows::core::{GUID, PCWSTR};

use super::readiness;
use crate::brain;
use crate::updater_core::{CheckStatus, DownloadedAsset, parse_check_json, parse_download_json, verify_file_sha256};

pub const PLATFORM_WINDOWS_X64: &str = "windows-x64";

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Locate the Python interpreter to drive `voxis.cli update`:
/// bundled `<install>\brain\python\python.exe` first, then `VOXIS_PYTHON`.
pub fn resolve_python() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(py) = brain::bundled_python(&exe)
    {
        return Some(py);
    }
    std::env::var_os("VOXIS_PYTHON")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
}

pub fn default_staging_dir() -> Option<PathBuf> {
    readiness::profile_dir().map(|p| p.join("updates").join("staged"))
}

fn run_cli_update_json(python: &Path, subcmd: &str, extra_args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new(python);
    cmd.args([
        "-I",
        "-B",
        "-m",
        "voxis.cli",
        "update",
        subcmd,
        "--json",
        "--platform",
        PLATFORM_WINDOWS_X64,
    ]);
    cmd.args(extra_args);
    let output = cmd
        .output()
        .map_err(|e| format!("updater: failed to run {}: {e}", python.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if stdout.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!(
                "updater: python update {subcmd} produced no output (status {:?})",
                output.status.code()
            )
        } else {
            format!("updater: {stderr}")
        });
    }
    Ok(stdout)
}

/// Check for updates via `python -I -m voxis.cli update check --json --platform windows-x64`.
pub fn check_for_updates(python: &Path, current_version: Option<&str>) -> Result<CheckStatus, String> {
    let mut args = Vec::new();
    if let Some(ver) = current_version {
        args.push("--current");
        args.push(ver);
    }
    let json = run_cli_update_json(python, "check", &args)?;
    parse_check_json(&json)
}

/// Download and SHA-256 verify an update via `python -I -m voxis.cli update download`.
pub fn download_update(python: &Path, to_dir: &Path, current_version: Option<&str>) -> Result<DownloadedAsset, String> {
    let to_str = to_dir.to_string_lossy().into_owned();
    let mut args = vec!["--to", to_str.as_str()];
    if let Some(ver) = current_version {
        args.push("--current");
        args.push(ver);
    }
    let json = run_cli_update_json(python, "download", &args)?;
    let asset = parse_download_json(&json)?;
    verify_file_sha256(&asset.path, &asset.sha256, Some(asset.size))?;
    Ok(asset)
}

/// Verify Windows Authenticode signature on `path` unconditionally via
/// `WinVerifyTrust`. When `expected_publisher` is `Some`, its trimmed string
/// must be non-empty and match the leaf signer certificate display name.
pub fn verify_authenticode(path: &Path, expected_publisher: Option<&str>) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!("updater: missing file to verify: {}", path.display()));
    }
    let expected = match expected_publisher {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("updater: empty expected publisher".into());
            }
            Some(trimmed)
        }
        None => None,
    };
    let path_str = path.to_string_lossy();
    let path_w = to_wide(&path_str);
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path_w.as_ptr()),
        ..Default::default()
    };
    let mut trust_data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file_info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        ..Default::default()
    };
    let mut action: GUID = WINTRUST_ACTION_GENERIC_VERIFY_V2;

    // SAFETY: WinVerifyTrust reads valid WINTRUST_FILE_INFO / WINTRUST_DATA and
    // state is always released with WTD_STATEACTION_CLOSE below.
    let status = unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut action,
            (&mut trust_data as *mut WINTRUST_DATA).cast::<c_void>(),
        )
    };

    let pub_check = if status == 0 {
        unsafe { verify_signer_certificate(&trust_data, expected) }
    } else {
        Err(format!(
            "updater: Authenticode verification failed (0x{:08x})",
            status as u32
        ))
    };

    trust_data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: releases the state handle allocated by WTD_STATEACTION_VERIFY.
    unsafe {
        let _ = WinVerifyTrust(
            HWND::default(),
            &mut action,
            (&mut trust_data as *mut WINTRUST_DATA).cast::<c_void>(),
        );
    }
    pub_check
}

unsafe fn verify_signer_certificate(trust_data: &WINTRUST_DATA, expected: Option<&str>) -> Result<(), String> {
    // SAFETY: trust_data holds an open WVT state handle from WTD_STATEACTION_VERIFY.
    unsafe {
        let prov = WTHelperProvDataFromStateData(trust_data.hWVTStateData);
        if prov.is_null() {
            return Err("updater: Authenticode state has no provider data".into());
        }
        let signer = WTHelperGetProvSignerFromChain(prov, 0, false, 0);
        if signer.is_null() {
            return Err("updater: Authenticode state has no signer".into());
        }
        let cert = WTHelperGetProvCertFromChain(signer, 0);
        if cert.is_null() || (*cert).pCert.is_null() {
            return Err("updater: Authenticode state has no certificate".into());
        }
        let mut buf = [0u16; 256];
        let n = CertGetNameStringW((*cert).pCert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut buf));
        let len = n.saturating_sub(1) as usize;
        let publisher = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
        if let Some(exp) = expected
            && !publisher.trim().eq_ignore_ascii_case(exp)
        {
            return Err(format!(
                "updater: signer {publisher:?} does not match expected publisher {exp:?}"
            ));
        }
        Ok(())
    }
}

/// Re-verify SHA-256 size/digest and Windows Authenticode unconditionally.
/// A null publisher never bypasses signature verification, and any failed
/// verification deletes the staged file so unverified payloads do not persist.
pub fn verify_staged_download(asset: &DownloadedAsset) -> Result<(), String> {
    let check = verify_file_sha256(&asset.path, &asset.sha256, Some(asset.size))
        .and_then(|()| verify_authenticode(&asset.path, asset.publisher.as_deref()));
    if check.is_err() {
        let _ = std::fs::remove_file(&asset.path);
    }
    check
}

/// Download a verified release installer into an owner-private staging folder,
/// confirming both SHA-256 and Windows Authenticode unconditionally.
pub fn download_and_stage_update(
    python: &Path,
    staging_dir: &Path,
    current_version: Option<&str>,
) -> Result<DownloadedAsset, String> {
    std::fs::create_dir_all(staging_dir).map_err(|e| format!("updater: create staging dir: {e}"))?;
    crate::ui::store::protect_private_path(staging_dir, false)?;
    let asset = download_update(python, staging_dir, current_version)?;
    verify_staged_download(&asset)?;
    Ok(asset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater_core::sha256_hex;

    #[test]
    fn unsigned_temp_binary_is_rejected_by_authenticode() {
        let tmp = std::env::temp_dir().join(format!("voxis-unsigned-{}.exe", std::process::id()));
        std::fs::write(&tmp, b"not a signed PE").unwrap();
        let err = verify_authenticode(&tmp, None).unwrap_err();
        let _ = std::fs::remove_file(&tmp);
        assert!(err.contains("Authenticode"), "{err}");
    }

    #[test]
    fn null_or_empty_publisher_never_bypasses_authenticode_and_deletes_unverified_stage() {
        let dir = std::env::temp_dir().join(format!("voxis-stage-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let msi = dir.join("Voxis-0.4.0-x64.msi");
        let bytes = b"fake unsigned msi payload";
        std::fs::write(&msi, bytes).unwrap();

        let err_empty = verify_authenticode(&msi, Some("   ")).unwrap_err();
        assert!(err_empty.contains("empty expected publisher"), "{err_empty}");

        let asset = DownloadedAsset {
            version: "0.4.0".into(),
            path: msi.clone(),
            sha256: sha256_hex(bytes),
            size: bytes.len() as u64,
            publisher: None,
        };
        let err = verify_staged_download(&asset).unwrap_err();
        assert!(err.contains("Authenticode"), "{err}");
        assert!(!msi.exists(), "unverified staged asset must be removed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
