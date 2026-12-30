//! OS shell execution (`open`), PNG -> `CF_DIB` clipboard copy, and frontmost
//! app identification for Windows.

use std::path::{Path, PathBuf};
use std::time::Duration;

use voxis_client_core::backend::ShellBackend;
use voxis_client_core::protocol::Mode;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, MAX_PATH};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_DIB;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    FOLDERID_AppsFolder, FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads,
    FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile, FOLDERID_Programs, FOLDERID_Videos, IShellItem, IShellItem2,
    KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, SHGetKnownFolderItem, SHGetKnownFolderPath,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, GetForegroundWindow, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
};
use windows::core::{GUID, Interface, PCWSTR, w};

// PKEY_AppUserModel_ID = {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5
const PKEY_AUMID: windows::Win32::Foundation::PROPERTYKEY = windows::Win32::Foundation::PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

use super::probe;
use crate::frame;
use crate::shell_target::{self, KnownFolder, OpenIntent};
use crate::winlist;

const CO_E_NOTINITIALIZED_HRESULT: i32 = 0x800401F0_u32 as i32;

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn known_folder_guid(folder: KnownFolder) -> &'static GUID {
    match folder {
        KnownFolder::Home => &FOLDERID_Profile,
        KnownFolder::Desktop => &FOLDERID_Desktop,
        KnownFolder::Documents => &FOLDERID_Documents,
        KnownFolder::Downloads => &FOLDERID_Downloads,
        KnownFolder::Music => &FOLDERID_Music,
        KnownFolder::Pictures => &FOLDERID_Pictures,
        KnownFolder::Videos => &FOLDERID_Videos,
    }
}

fn get_known_folder(folder_id: &GUID) -> Option<PathBuf> {
    // SAFETY: SHGetKnownFolderPath allocates a PWSTR freed via CoTaskMemFree.
    unsafe {
        let raw = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None).ok()?;
        let text = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0.cast()));
        text.map(PathBuf::from)
    }
}

fn reg_read_string(hive: HKEY, subkey: &str) -> Option<String> {
    let subkey_w = to_wide(subkey);
    let mut size_bytes = 0u32;
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    // SAFETY: query required buffer length for a registry string value.
    let status = unsafe {
        RegGetValueW(
            hive,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR::null(),
            flags,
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
            PCWSTR::null(),
            flags,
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
    let val = String::from_utf16_lossy(&slice[..len])
        .trim()
        .trim_matches('"')
        .to_string();
    (!val.is_empty()).then_some(val)
}

fn resolve_app_paths_registry(name: &str) -> Option<PathBuf> {
    let clean = name.trim();
    if clean.is_empty() {
        return None;
    }
    let candidates = if clean.to_ascii_lowercase().ends_with(".exe") {
        vec![clean.to_string()]
    } else {
        vec![format!("{clean}.exe"), clean.to_string()]
    };
    for exe in candidates {
        let subkey = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            if let Some(val) = reg_read_string(hive, &subkey) {
                let path = PathBuf::from(&val);
                if path.exists() {
                    return Some(path);
                }
            }
        }
    }
    None
}

fn norm_app_name(s: &str) -> String {
    s.trim()
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

fn find_lnk_in_dir(
    dir: &Path,
    target_raw: &str,
    target_norm: &str,
    depth: usize,
    partial: &mut Option<(usize, PathBuf)>,
) -> Option<PathBuf> {
    if depth > 4 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            subdirs.push(path);
            continue;
        }
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            if stem.eq_ignore_ascii_case(target_raw) {
                return Some(path);
            }
            let stem_norm = norm_app_name(stem);
            if !target_norm.is_empty() && stem_norm == target_norm {
                return Some(path);
            }
            if !target_norm.is_empty() && stem_norm.contains(target_norm) {
                let len = stem.len();
                if partial.as_ref().is_none_or(|(best_len, _)| len < *best_len) {
                    *partial = Some((len, path));
                }
            }
        }
    }
    for sub in subdirs {
        if let Some(found) = find_lnk_in_dir(&sub, target_raw, target_norm, depth + 1, partial) {
            return Some(found);
        }
    }
    None
}

fn resolve_start_menu_lnk(name: &str) -> Option<PathBuf> {
    let want_raw = name
        .trim()
        .strip_suffix(".exe")
        .or_else(|| name.trim().strip_suffix(".EXE"))
        .unwrap_or(name.trim());
    let want_norm = norm_app_name(want_raw);
    let mut partial = None;
    for folder_id in [&FOLDERID_Programs, &FOLDERID_CommonPrograms] {
        if let Some(dir) = get_known_folder(folder_id)
            && let Some(found) = find_lnk_in_dir(&dir, want_raw, &want_norm, 0, &mut partial)
        {
            return Some(found);
        }
    }
    partial.map(|(_, p)| p)
}

fn app_alias(name: &str) -> Option<&'static str> {
    match norm_app_name(name).as_str() {
        "edge" | "microsoftedge" => Some("msedge"),
        "chrome" | "googlechrome" => Some("chrome"),
        "brave" | "bravebrowser" => Some("brave"),
        "firefox" | "mozillafirefox" => Some("firefox"),
        "vscode" | "visualstudiocode" => Some("code"),
        "terminal" | "windowsterminal" => Some("wt"),
        "fileexplorer" | "explorer" => Some("explorer"),
        "commandprompt" | "cmd" => Some("cmd"),
        "powershell" | "windowspowershell" => Some("powershell"),
        "pwsh" => Some("pwsh"),
        "settings" | "windowssettings" => Some("ms-settings:"),
        "microsoftstore" | "store" => Some("ms-windows-store:"),
        "calculator" | "calc" => Some("calc"),
        "paint" | "mspaint" => Some("mspaint"),
        "telegram" | "telegramdesktop" => Some("telegram"),
        "discord" => Some("discord"),
        "spotify" => Some("spotify"),
        "whatsapp" => Some("whatsapp"),
        "vlc" | "vlcmediaplayer" => Some("vlc"),
        "zoom" => Some("zoom"),
        "obsidian" => Some("obsidian"),
        "notion" => Some("notion"),
        _ => None,
    }
}

fn known_program_paths(name: &str) -> Option<PathBuf> {
    let exe = match norm_app_name(name).as_str() {
        "brave" | "bravebrowser" => r"BraveSoftware\Brave-Browser\Application\brave.exe",
        "chrome" | "googlechrome" => r"Google\Chrome\Application\chrome.exe",
        "edge" | "microsoftedge" => r"Microsoft\Edge\Application\msedge.exe",
        "firefox" | "mozillafirefox" => r"Mozilla Firefox\firefox.exe",
        "vscode" | "visualstudiocode" => r"Programs\Microsoft VS Code\Code.exe",
        _ => return None,
    };
    for root in [
        std::env::var_os("PROGRAMFILES"),
        std::env::var_os("PROGRAMFILES(X86)"),
        std::env::var_os("LOCALAPPDATA"),
    ]
    .into_iter()
    .flatten()
    {
        let cand = PathBuf::from(root).join(exe);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn resolve_apps_folder(name: &str) -> Option<String> {
    let want_raw = name.trim();
    let want_norm = norm_app_name(want_raw);
    if want_norm.is_empty() {
        return None;
    }
    // SAFETY: COM shell item enumeration on FOLDERID_AppsFolder; all PWSTRs freed via CoTaskMemFree.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None).ok()?;
        let enum_items: windows::Win32::UI::Shell::IEnumShellItems = folder
            .BindToHandler(None, &windows::Win32::UI::Shell::BHID_EnumItems)
            .ok()?;
        let mut best_exact: Option<String> = None;
        let mut best_partial: Option<(usize, String)> = None;
        loop {
            let mut arr: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if enum_items.Next(&mut arr, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = arr[0].take() else { break };
            let disp = item
                .GetDisplayName(SIGDN_NORMALDISPLAY)
                .ok()
                .and_then(|p| {
                    let s = p.to_string().ok();
                    CoTaskMemFree(Some(p.0.cast()));
                    s
                })
                .unwrap_or_default();
            let disp_norm = norm_app_name(&disp);
            let matched_exact = disp.eq_ignore_ascii_case(want_raw) || disp_norm == want_norm;
            let matched_partial = !matched_exact && disp_norm.contains(&want_norm);
            if !matched_exact && !matched_partial {
                continue;
            }
            let aumid = item
                .cast::<IShellItem2>()
                .ok()
                .and_then(|s2| {
                    s2.GetPropertyStore(windows::Win32::UI::Shell::PropertiesSystem::GPS_DEFAULT)
                        .ok()
                })
                .and_then(|ps: IPropertyStore| ps.GetValue(&PKEY_AUMID).ok())
                .and_then(|pv| {
                    let raw = PropVariantToStringAlloc(&pv).ok()?;
                    let s = raw.to_string().ok();
                    CoTaskMemFree(Some(raw.0.cast()));
                    s
                });
            let target = aumid.map(|id| format!(r"shell:AppsFolder\{id}")).or_else(|| {
                item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok().and_then(|p| {
                    let s = p.to_string().ok();
                    CoTaskMemFree(Some(p.0.cast()));
                    s.map(|v| {
                        if v.contains("AppsFolder") {
                            v
                        } else {
                            format!(r"shell:AppsFolder\{v}")
                        }
                    })
                })
            });
            let Some(t) = target else { continue };
            if matched_exact {
                best_exact = Some(t);
                break;
            }
            let len = disp.len();
            if best_partial.as_ref().is_none_or(|(b, _)| len < *b) {
                best_partial = Some((len, t));
            }
        }
        best_exact.or_else(|| best_partial.map(|(_, t)| t))
    }
}

fn resolve_on_path(name: &str) -> Option<PathBuf> {
    resolve_on_path_ex(name, false)
}

fn resolve_on_path_ex(name: &str, exe_only: bool) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    resolve_on_path_in_var(name, exe_only, &path_var)
}

fn resolve_on_path_in_var(name: &str, exe_only: bool, path_var: &std::ffi::OsStr) -> Option<PathBuf> {
    let clean = name.trim();
    let has_ext = Path::new(clean).extension().is_some();
    let names: Vec<String> = if has_ext {
        vec![clean.to_string()]
    } else if exe_only {
        vec![format!("{clean}.exe")]
    } else {
        vec![format!("{clean}.exe"), format!("{clean}.cmd"), clean.to_string()]
    };
    for dir in std::env::split_paths(path_var) {
        for candidate in &names {
            let p = dir.join(candidate);
            if p.is_file() {
                if exe_only && !shell_target::is_safe_browser_path(&p.to_string_lossy()) {
                    continue;
                }
                return Some(p);
            }
        }
    }
    None
}

fn resolve_browser_executable(browser: &str) -> Result<String, String> {
    resolve_browser_executable_in_path(browser, std::env::var_os("PATH").as_deref())
}

fn resolve_browser_executable_in_path(browser: &str, path_var: Option<&std::ffi::OsStr>) -> Result<String, String> {
    let clean = browser.trim();
    let safe = |cand: PathBuf| -> Option<String> {
        let s = cand.to_string_lossy().into_owned();
        shell_target::is_safe_browser_path(&s).then_some(s)
    };
    if let Some(running) = resolve_running_browser_path(clean) {
        return Ok(running);
    }
    let alias = app_alias(clean);
    for cand in std::iter::once(clean).chain(alias) {
        if let Some(p) = resolve_app_paths_registry(cand).and_then(&safe) {
            return Ok(p);
        }
        if let Some(pv) = path_var
            && let Some(p) = resolve_on_path_in_var(cand, true, pv).and_then(&safe)
        {
            return Ok(p);
        }
        if let Some(p) = known_program_paths(cand).and_then(&safe) {
            return Ok(p);
        }
    }
    Err("off_target_app: unsafe or missing browser executable".into())
}

fn resolve_folder_or_app(target: &str) -> Result<String, String> {
    if let Some(kf) = shell_target::known_folder_alias(target) {
        return get_known_folder(known_folder_guid(kf))
            .map(|p| p.to_string_lossy().into_owned())
            .ok_or_else(|| format!("cannot resolve known folder {target:?}"));
    }
    let direct = Path::new(target);
    if direct.exists() {
        return Ok(target.to_string());
    }
    let alias = app_alias(target);
    if let Some(a) = alias
        && a.ends_with(':')
    {
        return Ok(a.to_string());
    }
    let stripped = target
        .trim()
        .trim_end_matches(" Browser")
        .trim_end_matches(" browser")
        .trim_end_matches(" App")
        .trim_end_matches(" app")
        .trim();
    let extra_short = (stripped != target.trim() && !stripped.is_empty()).then_some(stripped);
    for candidate in std::iter::once(target).chain(alias).chain(extra_short) {
        if let Some(p) = resolve_app_paths_registry(candidate) {
            return Ok(p.to_string_lossy().into_owned());
        }
        if let Some(p) = resolve_on_path(candidate) {
            return Ok(p.to_string_lossy().into_owned());
        }
        if let Some(p) = known_program_paths(candidate) {
            return Ok(p.to_string_lossy().into_owned());
        }
    }
    if let Some(p) = resolve_start_menu_lnk(target).or_else(|| extra_short.and_then(resolve_start_menu_lnk)) {
        return Ok(p.to_string_lossy().into_owned());
    }
    if let Some(uwp) = resolve_apps_folder(target).or_else(|| extra_short.and_then(resolve_apps_folder)) {
        return Ok(uwp);
    }
    Err(format!("bad_command: could not find app or folder {target:?}"))
}

fn resolve_running_browser_path(browser: &str) -> Option<String> {
    for w in probe::raw_windows() {
        let (pid, _) = winlist::owner(&w);
        if let Some(img) = probe::image_path(pid)
            && winlist::exe_matches(&img, browser)
            && shell_target::is_safe_browser_path(&img)
        {
            return Some(img);
        }
    }
    None
}

fn shell_execute(file: &str, params: Option<&str>, show: i32) -> Result<(), String> {
    let file_w = to_wide(file);
    let params_w = params.map(to_wide);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file_w.as_ptr()),
        lpParameters: params_w.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
        nShow: show,
        ..Default::default()
    };
    let prev_fg = unsafe {
        if show != SW_SHOWNOACTIVATE.0 {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        GetForegroundWindow()
    };
    // SAFETY: info and its wide strings stay alive for the duration of ShellExecuteExW.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| format!("shell open {file:?}: {e}"))?;
    if show != SW_SHOWNOACTIVATE.0 {
        // Give a newly opened window up to ~700ms to claim focus before any following `type` command runs.
        let deadline = std::time::Instant::now() + Duration::from_millis(700);
        while std::time::Instant::now() < deadline {
            let now_fg = unsafe { GetForegroundWindow() };
            if !now_fg.0.is_null() && now_fg != prev_fg {
                std::thread::sleep(Duration::from_millis(40));
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    Ok(())
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Result<Self, String> {
        for attempt in 0..5 {
            // SAFETY: null HWND associates clipboard with current task.
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(ClipboardGuard);
            }
            if attempt < 4 {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        Err("clipboard: could not open Windows clipboard".into())
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: paired with successful OpenClipboard.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn decode_png_to_bgra(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    // SAFETY: WIC COM calls with verified sizes and valid slices.
    unsafe {
        let factory: IWICImagingFactory = match CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) {
            Ok(f) => f,
            Err(e) if e.code().0 == CO_E_NOTINITIALIZED_HRESULT => {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e2| format!("clipboard: WIC factory: {e2}"))?
            }
            Err(e) => return Err(format!("clipboard: WIC factory: {e}")),
        };
        let stream = factory
            .CreateStream()
            .map_err(|e| format!("clipboard: WIC stream: {e}"))?;
        stream
            .InitializeFromMemory(png_bytes)
            .map_err(|e| format!("clipboard: PNG stream init: {e}"))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(|e| format!("clipboard: PNG decoder: {e}"))?;
        let frame = decoder.GetFrame(0).map_err(|e| format!("clipboard: PNG frame: {e}"))?;
        let (mut width, mut height) = (0u32, 0u32);
        frame
            .GetSize(&mut width, &mut height)
            .map_err(|e| format!("clipboard: PNG size: {e}"))?;
        if width == 0 || height == 0 {
            return Err("clipboard: empty PNG image".into());
        }
        let converter = factory
            .CreateFormatConverter()
            .map_err(|e| format!("clipboard: WIC converter: {e}"))?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|e| format!("clipboard: BGRA convert: {e}"))?;
        let stride = width
            .checked_mul(4)
            .ok_or_else(|| "clipboard: PNG stride overflow".to_string())?;
        let len = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "clipboard: PNG buffer overflow".to_string())?;
        let mut bgra = vec![0u8; len];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .map_err(|e| format!("clipboard: CopyPixels: {e}"))?;
        Ok((width, height, bgra))
    }
}

fn write_dib_clipboard(dib: &[u8]) -> Result<(), String> {
    let _clip = ClipboardGuard::open()?;
    // SAFETY: clipboard is open exclusively by this thread.
    unsafe {
        EmptyClipboard().map_err(|e| format!("clipboard: EmptyClipboard: {e}"))?;
        let hmem: HGLOBAL =
            GlobalAlloc(GMEM_MOVEABLE, dib.len()).map_err(|e| format!("clipboard: GlobalAlloc: {e}"))?;
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return Err("clipboard: GlobalLock failed".into());
        }
        std::ptr::copy_nonoverlapping(dib.as_ptr(), ptr.cast(), dib.len());
        let _ = GlobalUnlock(hmem);
        if let Err(e) = SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(hmem.0))) {
            let _ = GlobalFree(Some(hmem));
            return Err(format!("clipboard: SetClipboardData: {e}"));
        }
    }
    Ok(())
}

fn foreground_image() -> Option<(u32, String)> {
    // SAFETY: GetForegroundWindow is a plain read.
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return None;
    }
    let (pid, _) = probe::owner_of(fg);
    let pid = if pid != 0 { pid } else { probe::pid_of(fg) };
    probe::start_time(pid)?;
    let path = probe::image_path(pid)?;
    Some((pid, path))
}

#[derive(Default)]
pub struct WinShell;

impl ShellBackend for WinShell {
    fn open_target(&mut self, target: &str, mode: Mode, bound_app: Option<&str>) -> Result<&'static str, String> {
        let intent = shell_target::classify_open(target, mode, bound_app)?;
        if mode == Mode::DryRun {
            return Ok("dry-run");
        }
        let show = if mode == Mode::Background {
            SW_SHOWNOACTIVATE.0
        } else {
            SW_SHOWNORMAL.0
        };
        match intent {
            OpenIntent::Url { url, .. } => {
                shell_execute(&url, None, show)?;
                Ok("shell-open")
            }
            OpenIntent::UrlInBrowser { url, browser } => {
                let browser_path = resolve_browser_executable(&browser)?;
                if !shell_target::is_safe_browser_path(&browser_path) {
                    return Err("off_target_app: refused non-executable browser target".into());
                }
                shell_execute(&browser_path, Some(&url), show)?;
                Ok("shell-open")
            }
            OpenIntent::FolderOrApp { target } => {
                let resolved = resolve_folder_or_app(&target)?;
                shell_execute(&resolved, None, show)?;
                Ok("shell-open")
            }
        }
    }

    fn copy_image(&mut self, png_bytes: &[u8], mode: Mode) -> Result<&'static str, String> {
        if mode == Mode::Guide {
            return Err("bad_command: guide mode never acts".into());
        }
        let (width, height, bgra) = decode_png_to_bgra(png_bytes)?;
        let dib = frame::bgra_to_dib(width, height, &bgra)?;
        if mode == Mode::DryRun {
            return Ok("dry-run");
        }
        write_dib_clipboard(&dib)?;
        Ok("clipboard")
    }

    fn frontmost_app(&mut self) -> Option<(u32, String)> {
        let (pid, path) = foreground_image()?;
        let file = path.rsplit(['\\', '/']).next().unwrap_or(&path);
        let stem = file
            .strip_suffix(".exe")
            .or_else(|| file.strip_suffix(".EXE"))
            .unwrap_or(file);
        if stem.is_empty() {
            return None;
        }
        Some((pid, stem.chars().take(MAX_PATH as usize).collect()))
    }

    fn media_state(&mut self) -> Option<String> {
        super::media::current_media_state()
    }

    fn frontmost_bundle(&mut self) -> Option<String> {
        let (_, path) = foreground_image()?;
        let file = path.rsplit(['\\', '/']).next().unwrap_or(&path);
        if file.is_empty() {
            return None;
        }
        let mut s = file.to_string();
        while s.len() > 255 {
            s.pop();
        }
        Some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_known_folders_and_system_notepad() {
        let docs = resolve_folder_or_app("Documents").unwrap();
        assert!(!docs.is_empty());
        let notepad = resolve_folder_or_app("notepad").unwrap();
        assert!(notepad.to_ascii_lowercase().ends_with("notepad.exe"), "{notepad}");
    }

    #[test]
    fn dry_run_open_validates_without_launching() {
        let mut sh = WinShell;
        assert_eq!(
            sh.open_target("https://example.com", Mode::DryRun, None).unwrap(),
            "dry-run"
        );
        assert!(
            sh.open_target("file:///C:/Windows/cmd.exe", Mode::DryRun, None)
                .is_err()
        );
        assert!(sh.open_target("https://example.com/\"q\"", Mode::DryRun, None).is_err());
        assert!(sh.open_target("calc", Mode::Drive, Some("notepad")).is_err());

        // Prevent unsafe .cmd / .bat browser shims on PATH from resolving as browser executables.
        let dir = std::env::temp_dir().join(format!("voxis-browser-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("custombrowser.cmd"), "@echo evil").unwrap();
        std::fs::write(dir.join("custombrowser.bat"), "@echo evil").unwrap();
        let path_w = std::ffi::OsString::from(format!("{};", dir.to_string_lossy()));
        let res_cmd = resolve_browser_executable_in_path("custombrowser", Some(path_w.as_os_str()));
        let res_bat = resolve_browser_executable_in_path("custombrowser.bat", Some(path_w.as_os_str()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(res_cmd.is_err(), "resolved unsafe .cmd browser: {res_cmd:?}");
        assert!(res_bat.is_err(), "resolved unsafe .bat browser: {res_bat:?}");
    }

    #[test]
    fn resolves_common_aliases_and_settings_uri() {
        assert_eq!(resolve_folder_or_app("settings").unwrap(), "ms-settings:");
        let explorer = resolve_folder_or_app("file explorer").unwrap();
        assert!(explorer.to_ascii_lowercase().ends_with("explorer.exe"), "{explorer}");
    }
}
