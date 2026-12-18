//! Private ACL application and atomic Win32 file replacement (`ReplaceFileW` /
//! `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`).

use std::path::Path;

/// Apply private ACL on Windows (`OWNER` + `SYSTEM` + `Administrators`, protected DACL).
#[cfg(windows)]
pub fn protect_private_path(path: &Path, is_dir: bool) -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, SET_ACCESS,
        SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER, TRUSTEE_W,
    };
    use windows::Win32::Security::{
        ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, GetTokenInformation, NO_INHERITANCE, OBJECT_INHERIT_ACE,
        PROTECTED_DACL_SECURITY_INFORMATION, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::PCWSTR;

    struct LocalMem(HLOCAL);
    impl Drop for LocalMem {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: allocated by Win32 security APIs and freed with LocalFree.
                unsafe {
                    let _ = LocalFree(Some(self.0));
                }
            }
        }
    }

    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok)
            .map_err(|e| format!("acl: OpenProcessToken: {e}"))?;
        let mut len = 0u32;
        let _ = GetTokenInformation(tok, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        let res = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len);
        let _ = CloseHandle(tok);
        res.map_err(|e| format!("acl: GetTokenInformation: {e}"))?;
        let token_user = &*(buf.as_ptr() as *const TOKEN_USER);
        let user_sid = token_user.User.Sid;

        let mut sys_sid = PSID::default();
        let mut admin_sid = PSID::default();
        let sys_w: Vec<u16> = "S-1-5-18\0".encode_utf16().collect();
        let adm_w: Vec<u16> = "S-1-5-32-544\0".encode_utf16().collect();
        ConvertStringSidToSidW(PCWSTR(sys_w.as_ptr()), &mut sys_sid).map_err(|e| format!("acl: SYSTEM SID: {e}"))?;
        let _g_sys = LocalMem(HLOCAL(sys_sid.0));
        ConvertStringSidToSidW(PCWSTR(adm_w.as_ptr()), &mut admin_sid).map_err(|e| format!("acl: Admin SID: {e}"))?;
        let _g_adm = LocalMem(HLOCAL(admin_sid.0));

        let inherit = if is_dir {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            NO_INHERITANCE
        };
        let access_mask = 0x001F_01FFu32; // FILE_ALL_ACCESS
        let sids = [user_sid, sys_sid, admin_sid];
        let mut eas: [EXPLICIT_ACCESS_W; 3] = std::mem::zeroed();
        for (i, sid) in sids.iter().enumerate() {
            eas[i] = EXPLICIT_ACCESS_W {
                grfAccessPermissions: access_mask,
                grfAccessMode: SET_ACCESS,
                grfInheritance: inherit,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: std::ptr::null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_USER,
                    ptstrName: windows::core::PWSTR(sid.0.cast()),
                },
            };
            let _ = GRANT_ACCESS;
        }
        let mut new_dacl: *mut ACL = std::ptr::null_mut();
        let rc = SetEntriesInAclW(Some(&eas), None, &mut new_dacl);
        if rc.0 != 0 {
            return Err(format!("acl: SetEntriesInAclW failed ({})", rc.0));
        }
        let _g_acl = LocalMem(HLOCAL(new_dacl.cast()));
        let path_w: Vec<u16> = path.to_string_lossy().encode_utf16().chain(Some(0)).collect();
        let rc2 = SetNamedSecurityInfoW(
            PCWSTR(path_w.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(new_dacl),
            None,
        );
        if rc2.0 != 0 {
            return Err(format!("acl: SetNamedSecurityInfoW failed ({})", rc2.0));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn protect_private_path(_path: &Path, _is_dir: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn replace_file_atomic_win32(tmp: &Path, dest: &Path, private_acl: bool) -> Result<(), String> {
    use std::thread;
    use std::time::Duration;
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, GetLastError,
    };
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW,
    };
    use windows::core::PCWSTR;

    let tmp_w: Vec<u16> = tmp
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let dest_w: Vec<u16> = dest
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();

    const BACKOFF_MS: &[u64] = &[5, 10, 20, 40, 60, 80];
    let mut attempt = 0usize;
    loop {
        let res = if !private_acl && dest.exists() {
            // Preserve existing security properties on non-private targets via ReplaceFileW.
            // SAFETY: null-terminated UTF-16 paths remain valid across call; no backup file requested.
            match unsafe {
                ReplaceFileW(
                    PCWSTR(dest_w.as_ptr()),
                    PCWSTR(tmp_w.as_ptr()),
                    PCWSTR::null(),
                    REPLACEFILE_IGNORE_MERGE_ERRORS,
                    None,
                    None,
                )
            } {
                Ok(()) => Ok(()),
                Err(_) if unsafe { GetLastError() } == ERROR_FILE_NOT_FOUND => unsafe {
                    MoveFileExW(
                        PCWSTR(tmp_w.as_ptr()),
                        PCWSTR(dest_w.as_ptr()),
                        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                    )
                },
                Err(e) => Err(e),
            }
        } else {
            // SAFETY: null-terminated UTF-16 paths remain valid across call; temp ACL is already set if private_acl.
            unsafe {
                MoveFileExW(
                    PCWSTR(tmp_w.as_ptr()),
                    PCWSTR(dest_w.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            }
        };

        match res {
            Ok(()) => return Ok(()),
            Err(err) => {
                let code = unsafe { GetLastError() };
                let transient =
                    code == ERROR_SHARING_VIOLATION || code == ERROR_ACCESS_DENIED || code == ERROR_LOCK_VIOLATION;
                if transient && attempt < BACKOFF_MS.len() {
                    thread::sleep(Duration::from_millis(BACKOFF_MS[attempt]));
                    attempt += 1;
                    continue;
                }
                return Err(format!("commit {}: {err} (win32 {})", dest.display(), code.0));
            }
        }
    }
}

pub fn write_atomic_private(path: &Path, content: &str, private_acl: bool) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let dir = path.parent().ok_or_else(|| "invalid destination path".to_string())?;
    let dir_existed = dir.exists();
    std::fs::create_dir_all(dir).map_err(|e| format!("create dir {}: {e}", dir.display()))?;
    if private_acl && !dir_existed {
        let _ = protect_private_path(dir, true);
    }

    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("data.json");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));

    struct TmpGuard<'a>(&'a Path, bool);
    impl Drop for TmpGuard<'_> {
        fn drop(&mut self) {
            if self.1 {
                let _ = std::fs::remove_file(self.0);
            }
        }
    }
    let mut guard = TmpGuard(&tmp, true);

    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("open {}: {e}", tmp.display()))?;
        f.write_all(content.as_bytes())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        f.sync_all().map_err(|e| format!("sync {}: {e}", tmp.display()))?;
    }

    // Apply private ACLs to the temp file BEFORE atomic replacement so the destination
    // never briefly exists with permissive inherited ACLs and existing ACLs are never dropped before replace.
    if private_acl {
        protect_private_path(&tmp, false)?;
    }

    #[cfg(windows)]
    replace_file_atomic_win32(&tmp, path, private_acl)?;

    #[cfg(not(windows))]
    std::fs::rename(&tmp, path).map_err(|e| format!("commit {}: {e}", path.display()))?;

    guard.1 = false;
    Ok(())
}
