//! Windows Credential Manager backend (`ai.voxis.app/<KEY>`).
//!
//! Stores API keys and secrets securely in the user's Windows Vault via
//! `CredWriteW`, `CredReadW`, `CredDeleteW`, and `CredEnumerateW`.

use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredEnumerateW, CredFree, CredReadW,
    CredWriteW,
};
use windows::core::{PCWSTR, PWSTR};

const TARGET_PREFIX: &str = "ai.voxis.app/";

pub fn target_name(key: &str) -> String {
    format!("{TARGET_PREFIX}{}", key.trim())
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("creds: {what}: {e}")
}

/// Store or update a secret under `ai.voxis.app/<key>`.
pub fn set(key: &str, secret: &str) -> Result<(), String> {
    let clean = key.trim();
    if clean.is_empty() {
        return Err("creds: key name cannot be empty".into());
    }
    let mut target_w = to_wide(&target_name(clean));
    let mut blob = secret.as_bytes().to_vec();
    let blob_len = u32::try_from(blob.len()).map_err(|_| "creds: secret too large".to_string())?;
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target_w.as_mut_ptr()),
        CredentialBlobSize: blob_len,
        CredentialBlob: if blob.is_empty() {
            std::ptr::null_mut()
        } else {
            blob.as_mut_ptr()
        },
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        ..Default::default()
    };
    // SAFETY: target_w and blob stay alive and unmodified for the duration of CredWriteW.
    unsafe { CredWriteW(&cred, 0) }.map_err(err("CredWriteW"))
}

/// Read a secret from `ai.voxis.app/<key>`; returns `Ok(None)` when absent.
pub fn get(key: &str) -> Result<Option<String>, String> {
    let clean = key.trim();
    if clean.is_empty() {
        return Ok(None);
    }
    let target_w = to_wide(&target_name(clean));
    let mut pcred: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: target_w is null-terminated; CredReadW allocates pcred which is freed via CredFree.
    let res = unsafe { CredReadW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None, &mut pcred) };
    if let Err(e) = res {
        if e.code() == ERROR_NOT_FOUND.into() {
            return Ok(None);
        }
        return Err(err("CredReadW")(e));
    }
    if pcred.is_null() {
        return Ok(None);
    }
    // SAFETY: pcred is non-null from a successful CredReadW; CredFree frees it before return.
    let out = unsafe {
        let cred = &*pcred;
        let bytes = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
        };
        let value = String::from_utf8_lossy(bytes).into_owned();
        CredFree(pcred.cast());
        value
    };
    Ok(Some(out))
}

/// Delete `ai.voxis.app/<key>` (no-op if not present).
pub fn delete(key: &str) -> Result<(), String> {
    let clean = key.trim();
    if clean.is_empty() {
        return Ok(());
    }
    let target_w = to_wide(&target_name(clean));
    // SAFETY: target_w is a valid null-terminated UTF-16 string.
    match unsafe { CredDeleteW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_NOT_FOUND.into() => Ok(()),
        Err(e) => Err(err("CredDeleteW")(e)),
    }
}

/// List stored Voxis credential key names (without the `ai.voxis.app/` prefix).
pub fn list_keys() -> Result<Vec<String>, String> {
    let filter_w = to_wide("ai.voxis.app/*");
    let mut count = 0u32;
    let mut creds: *mut *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: filter_w is null-terminated; CredEnumerateW allocates creds freed via CredFree.
    let res = unsafe { CredEnumerateW(PCWSTR(filter_w.as_ptr()), None, &mut count, &mut creds) };
    if let Err(e) = res {
        if e.code() == ERROR_NOT_FOUND.into() {
            return Ok(Vec::new());
        }
        return Err(err("CredEnumerateW")(e));
    }
    if creds.is_null() || count == 0 {
        return Ok(Vec::new());
    }
    // SAFETY: creds points to `count` CREDENTIALW pointers, all freed via CredFree.
    let mut out = unsafe {
        let slice = std::slice::from_raw_parts(creds, count as usize);
        let mut names = Vec::with_capacity(slice.len());
        for &ptr in slice {
            if ptr.is_null() {
                continue;
            }
            let target = (*ptr).TargetName.to_string().unwrap_or_default();
            if let Some(key) = target.strip_prefix(TARGET_PREFIX) {
                names.push(key.to_string());
            }
        }
        CredFree(creds.cast());
        names
    };
    out.sort();
    out.dedup();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = delete(&self.0);
        }
    }

    #[test]
    fn stores_reads_lists_and_deletes_credential() {
        let key = format!("VOXIS_TEST_CRED_{}", std::process::id());
        let _guard = Cleanup(key.clone());
        let _ = delete(&key);
        assert_eq!(get(&key).unwrap(), None);
        set(&key, "sk-test-secret-1234").unwrap();
        assert_eq!(get(&key).unwrap().as_deref(), Some("sk-test-secret-1234"));
        let keys = list_keys().unwrap();
        assert!(keys.contains(&key), "listed keys: {keys:?}");
        delete(&key).unwrap();
        assert_eq!(get(&key).unwrap(), None);
    }
}
