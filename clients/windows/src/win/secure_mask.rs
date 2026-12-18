//! Fail-closed password field detection and pixel redaction via UI Automation.
//!
//! Before any frame is JPEG-encoded and sent to the brain:
//! 1. Probe `IUIAutomation::GetFocusedElement` (plus foreground token elevation)
//!    for elevated/inaccessible focus (`AccessDenied`) or an unlocated focused
//!    password field (`NoBounds`). Either holds the frame (`Err("frame held: ...")`).
//! 2. Scan visible/target windows (bounded by node cap and 0.3 s budget) for
//!    `UIA_IsPasswordPropertyId == true` and black out every matching rectangle
//!    via `frame::redact` before WIC JPEG encoding.

use std::time::{Duration, Instant};

use voxis_client_core::privacy::TargetBinding;
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, E_FAIL, ERROR_ACCESS_DENIED, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCacheRequest, IUIAutomationCondition, IUIAutomationElement,
    TreeScope_Subtree, UIA_BoundingRectanglePropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::Error;

use super::probe;
use crate::frame::{self, Bgra};
use crate::uia::{self, SecureFocusCheck, SecureVerdict};
use crate::winlist;

const MAX_SCAN_NODES: usize = 1500;
const SCAN_BUDGET: Duration = Duration::from_millis(300);
const REDACT_PAD_PX: i64 = 4;
const UIA_E_ELEMENTNOTAVAILABLE_HRESULT: i32 = 0x80040201_u32 as i32;
const CO_E_NOTINITIALIZED_HRESULT: i32 = 0x800401F0_u32 as i32;

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: valid Win32 handle owned exclusively by this guard.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn process_is_elevated(process: HANDLE) -> Result<bool, Error> {
    let mut tok = HANDLE::default();
    // SAFETY: valid process handle and out pointer.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut tok) }?;
    let tok = OwnedHandle(tok);
    let mut elev = TOKEN_ELEVATION::default();
    let mut ret_len = 0u32;
    // SAFETY: valid token handle and properly sized out buffer.
    unsafe {
        GetTokenInformation(
            tok.0,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
    }?;
    Ok(elev.TokenIsElevated != 0)
}

/// True when the current foreground window belongs to a higher-privilege or
/// elevated process that an unelevated Voxis client cannot inspect.
fn is_foreground_inaccessible() -> bool {
    // SAFETY: GetForegroundWindow is a plain read.
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return false;
    }
    let pid = probe::pid_of(fg);
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return false;
    }
    // SAFETY: read-only query handle on the foreground window's process.
    let proc_handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => OwnedHandle(h),
        Err(e) => {
            return e.code() == ERROR_ACCESS_DENIED.into() || e.code() == E_ACCESSDENIED;
        }
    };
    let self_elevated = unsafe { process_is_elevated(GetCurrentProcess()) }.unwrap_or(false);
    if self_elevated {
        return false;
    }
    match process_is_elevated(proc_handle.0) {
        Ok(target_elevated) => target_elevated,
        Err(e) => e.code() == ERROR_ACCESS_DENIED.into() || e.code() == E_ACCESSDENIED,
    }
}

fn is_element_gone(e: &Error) -> bool {
    e.code().0 == UIA_E_ELEMENTNOTAVAILABLE_HRESULT
}

fn rects_intersect(a: [f64; 4], b: [f64; 4]) -> bool {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    x2 > x1 && y2 > y1
}

struct UiaCtx {
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    pw_cond: IUIAutomationCondition,
}

impl UiaCtx {
    fn new() -> Result<Self, String> {
        // SAFETY: COM apartment initialized on demand if missing on caller thread.
        unsafe {
            let uia: IUIAutomation = match CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) {
                Ok(u) => u,
                Err(e) if e.code().0 == CO_E_NOTINITIALIZED_HRESULT => {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                        .map_err(|e2| format!("CUIAutomation: {e2}"))?
                }
                Err(e) => return Err(format!("CUIAutomation: {e}")),
            };
            let cache = uia
                .CreateCacheRequest()
                .map_err(|e| format!("cache request: {e}"))?;
            for prop in [
                UIA_BoundingRectanglePropertyId,
                UIA_IsPasswordPropertyId,
                UIA_IsOffscreenPropertyId,
            ] {
                cache
                    .AddProperty(prop)
                    .map_err(|e| format!("cache property: {e}"))?;
            }
            let pw_cond = uia
                .CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(true))
                .map_err(|e| format!("password condition: {e}"))?;
            Ok(UiaCtx { uia, cache, pw_cond })
        }
    }
}

pub struct SecureMask {
    ctx: Option<UiaCtx>,
}

impl Default for SecureMask {
    fn default() -> Self {
        Self::new()
    }
}

impl SecureMask {
    pub fn new() -> Self {
        SecureMask {
            ctx: UiaCtx::new().ok(),
        }
    }

    fn ensure_ctx(&mut self) -> Result<&UiaCtx, String> {
        if self.ctx.is_none() {
            self.ctx = Some(UiaCtx::new()?);
        }
        Ok(self.ctx.as_ref().unwrap())
    }

    fn check_focus(&mut self) -> SecureFocusCheck {
        let uia = match self.ensure_ctx() {
            Ok(c) => c.uia.clone(),
            Err(e) => return SecureFocusCheck::Unknown(e),
        };
        if is_foreground_inaccessible() {
            return SecureFocusCheck::AccessDenied;
        }
        // SAFETY: read-only UIA focus query.
        let el: IUIAutomationElement = match unsafe { uia.GetFocusedElement() } {
            Ok(el) => el,
            Err(e) => {
                if e.code() == E_ACCESSDENIED || is_foreground_inaccessible() {
                    return SecureFocusCheck::AccessDenied;
                }
                if is_element_gone(&e) || e.code() == E_FAIL {
                    return SecureFocusCheck::None;
                }
                return SecureFocusCheck::Unknown(e.to_string());
            }
        };
        // SAFETY: read-only UIA properties on focused element.
        let is_pw = match unsafe { el.CurrentIsPassword() } {
            Ok(b) => b.as_bool(),
            Err(e) => {
                if e.code() == E_ACCESSDENIED || is_foreground_inaccessible() {
                    return SecureFocusCheck::AccessDenied;
                }
                if is_element_gone(&e) {
                    return SecureFocusCheck::None;
                }
                return SecureFocusCheck::Unknown(e.to_string());
            }
        };
        if !is_pw {
            return SecureFocusCheck::None;
        }
        // SAFETY: read-only bounding rectangle of focused password control.
        match unsafe { el.CurrentBoundingRectangle() } {
            Ok(r) => {
                let rect = [
                    r.left as f64,
                    r.top as f64,
                    (r.right - r.left) as f64,
                    (r.bottom - r.top) as f64,
                ];
                if uia::valid_screen_rect(rect) {
                    SecureFocusCheck::Secure { rect }
                } else {
                    SecureFocusCheck::NoBounds
                }
            }
            Err(_) => SecureFocusCheck::NoBounds,
        }
    }

    fn scan_password_rects(&mut self, region: [f64; 4], target: Option<TargetBinding>) -> Vec<[f64; 4]> {
        let Ok(ctx) = self.ensure_ctx() else {
            return Vec::new();
        };
        let uia = ctx.uia.clone();
        let cache = ctx.cache.clone();
        let pw_cond = ctx.pw_cond.clone();

        let raw = probe::raw_windows();
        // Put the foreground window first if present so its password fields are
        // never starved by background windows under the time/node budget.
        let fg_raw = unsafe { GetForegroundWindow() }.0 as isize;
        let mut roots: Vec<isize> = Vec::new();
        let mut push_root = |h: isize| {
            if h != 0 && !roots.contains(&h) {
                roots.push(h);
            }
        };
        let mut candidates: Vec<(isize, [f64; 4])> = Vec::new();
        for w in &raw {
            if !w.on_screen() {
                continue;
            }
            let r = w.rect();
            if !rects_intersect(r, region) {
                continue;
            }
            if let Some(binding) = target {
                let (pid, root) = winlist::owner(w);
                if pid == binding.pid && probe::start_time(pid) == Some(binding.start_time) {
                    candidates.push((root, r));
                }
            } else if !winlist::is_shell_window(&w.class) {
                let (_, root) = winlist::owner(w);
                candidates.push((root, r));
            }
        }
        if fg_raw != 0
            && let Some(pos) = candidates.iter().position(|(h, _)| *h == fg_raw)
        {
            let (h, _) = candidates.remove(pos);
            push_root(h);
        }
        for (h, _) in candidates {
            push_root(h);
        }

        let start = Instant::now();
        let mut scanned_nodes = 0usize;
        let mut out = Vec::new();

        for hwnd in roots {
            if start.elapsed() >= SCAN_BUDGET || scanned_nodes >= MAX_SCAN_NODES {
                break;
            }
            // SAFETY: read-only UIA tree query scoped to this visible HWND.
            let Ok(root) = (unsafe { uia.ElementFromHandle(probe::hwnd(hwnd)) }) else {
                continue;
            };
            // SAFETY: cached FindAll filtering server-side to IsPassword == true.
            let Ok(arr) = (unsafe { root.FindAllBuildCache(TreeScope_Subtree, &pw_cond, &cache) }) else {
                continue;
            };
            let len = unsafe { arr.Length() }.unwrap_or(0).max(0) as usize;
            for i in 0..len {
                if start.elapsed() >= SCAN_BUDGET || scanned_nodes >= MAX_SCAN_NODES {
                    break;
                }
                scanned_nodes += 1;
                let Ok(el) = (unsafe { arr.GetElement(i as i32) }) else {
                    continue;
                };
                let offscreen = unsafe { el.CachedIsOffscreen() }
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                if offscreen {
                    continue;
                }
                let is_pw = unsafe { el.CachedIsPassword() }
                    .map(|b| b.as_bool())
                    .unwrap_or(false);
                if !is_pw {
                    continue;
                }
                if let Ok(r) = unsafe { el.CachedBoundingRectangle() } {
                    let rect = [
                        r.left as f64,
                        r.top as f64,
                        (r.right - r.left) as f64,
                        (r.bottom - r.top) as f64,
                    ];
                    if uia::valid_screen_rect(rect) && rects_intersect(rect, region) {
                        out.push(rect);
                    }
                }
            }
        }
        out
    }

    /// Inspect focus & visible password fields, holding the frame on failure or
    /// elevated focus and blacking out all detected password rectangles on `img`.
    pub fn apply(
        &mut self,
        img: &mut Bgra,
        region: [f64; 4],
        target: Option<TargetBinding>,
    ) -> Result<Vec<[i64; 4]>, String> {
        let focus = self.check_focus();
        let scanned = self.scan_password_rects(region, target);
        match uia::evaluate_secure_mask(focus, scanned) {
            SecureVerdict::Hold(reason) => Err(reason),
            SecureVerdict::Mask(screen_rects) => {
                let frame_size = [img.width, img.height];
                let mut frame_rects = Vec::new();
                for sr in screen_rects {
                    if let Some(fr) = frame::screen_rect_to_frame_px(sr, region, frame_size, REDACT_PAD_PX)
                        && !frame_rects.contains(&fr)
                    {
                        frame_rects.push(fr);
                    }
                }
                if !frame_rects.is_empty() {
                    frame::redact(img, &frame_rects);
                }
                Ok(frame_rects)
            }
        }
    }
}
