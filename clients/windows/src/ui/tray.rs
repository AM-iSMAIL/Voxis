//! Windows system tray (`Shell_NotifyIconW`) integration: programmatic Drop HICON
//! (Windows taskbar light/dark theme aware + active orange dot), dynamic tooltip,
//! left-click main Voxis window restore/open, and right-click native popup menu.

use std::ptr;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, HDC, HGDIOBJ,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, HICON, ICONINFO,
    MF_SEPARATOR, MF_STRING, PostMessageW, SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
    WM_APP, WM_NULL,
};
use windows::core::{BOOL, PCWSTR};

use super::controls::render_offscreen;
use super::render::D2DEngine;
use super::theme::{BuddyState, Palette, Rgba, system_uses_light_theme};

pub const WM_APP_TRAY: u32 = WM_APP + 55;
const TRAY_UID: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    OpenCommandBox,
    OpenHistory,
    OpenSettings,
    OpenOnboarding,
    CheckForUpdates,
    Quit,
}

impl TrayAction {
    fn menu_id(self) -> usize {
        match self {
            Self::OpenCommandBox => 101,
            Self::OpenHistory => 102,
            Self::CheckForUpdates => 103,
            Self::OpenSettings => 105,
            Self::OpenOnboarding => 106,
            Self::Quit => 107,
        }
    }

    fn from_menu_id(id: i32) -> Option<Self> {
        match id {
            101 => Some(Self::OpenCommandBox),
            102 => Some(Self::OpenHistory),
            103 => Some(Self::CheckForUpdates),
            105 => Some(Self::OpenSettings),
            106 => Some(Self::OpenOnboarding),
            107 => Some(Self::Quit),
            _ => None,
        }
    }
}

pub struct TrayIcon {
    hwnd: HWND,
    added: bool,
    active_icon: bool,
    light_taskbar: bool,
    last_tooltip: String,
    hicon: Option<HICON>,
}

impl TrayIcon {
    pub fn new(hwnd: HWND, engine: &D2DEngine, tooltip: &str, active: bool) -> Result<Self, String> {
        let light_taskbar = system_uses_light_theme();
        let hicon = build_drop_hicon(engine, light_taskbar, active)?;
        let mut tray = Self {
            hwnd,
            added: false,
            active_icon: active,
            light_taskbar,
            last_tooltip: tooltip.to_string(),
            hicon: Some(hicon),
        };
        let nid = tray.build_nid(tooltip);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        if !ok {
            return Err("Shell_NotifyIconW(NIM_ADD) failed".into());
        }
        tray.added = true;
        Ok(tray)
    }

    pub fn update(&mut self, engine: &D2DEngine, tooltip: &str, active: bool) {
        if !self.added {
            return;
        }
        let light_taskbar = system_uses_light_theme();
        let icon_changed = light_taskbar != self.light_taskbar || active != self.active_icon;
        let tip_changed = tooltip != self.last_tooltip;
        if !icon_changed && !tip_changed {
            return;
        }
        if icon_changed && let Ok(new_icon) = build_drop_hicon(engine, light_taskbar, active) {
            if let Some(old) = self.hicon.replace(new_icon) {
                unsafe {
                    let _ = DestroyIcon(old);
                }
            }
            self.light_taskbar = light_taskbar;
            self.active_icon = active;
        }
        self.last_tooltip = tooltip.to_string();
        let mut nid = self.build_nid(tooltip);
        nid.uFlags = NIF_MESSAGE
            | NIF_TIP
            | if self.hicon.is_some() {
                NIF_ICON
            } else {
                Default::default()
            };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_context_menu(&self, update_title: &str) -> Option<TrayAction> {
        let menu = unsafe { CreatePopupMenu().ok()? };
        let append = |label: &str, action: TrayAction| {
            let w: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
            unsafe {
                let _ = AppendMenuW(menu, MF_STRING, action.menu_id(), PCWSTR(w.as_ptr()));
            }
        };
        let sep = || unsafe {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        };

        append("Open Voxis", TrayAction::OpenCommandBox);
        append("History...", TrayAction::OpenHistory);
        sep();
        append(update_title, TrayAction::CheckForUpdates);
        sep();
        append("Settings...", TrayAction::OpenSettings);
        append("Onboarding...", TrayAction::OpenOnboarding);
        sep();
        append("Quit Voxis", TrayAction::Quit);

        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.hwnd);
        }
        let chosen =
            unsafe { TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, self.hwnd, None).0 };
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
        }
        TrayAction::from_menu_id(chosen)
    }

    fn build_nid(&self, tooltip: &str) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE
                | NIF_TIP
                | if self.hicon.is_some() {
                    NIF_ICON
                } else {
                    Default::default()
                },
            uCallbackMessage: WM_APP_TRAY,
            hIcon: self.hicon.unwrap_or_default(),
            ..Default::default()
        };
        write_wide_buf(&mut nid.szTip, tooltip);
        nid
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.added {
            let nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_UID,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
        if let Some(ic) = self.hicon.take() {
            unsafe {
                let _ = DestroyIcon(ic);
            }
        }
    }
}

fn write_wide_buf(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let max_chars = dst.len().saturating_sub(1);
    for (slot, unit) in dst.iter_mut().take(max_chars).zip(text.encode_utf16()) {
        *slot = unit;
    }
}

/// Renders the Drop silhouette + optional orange canopy activity dot cleanly via
/// Direct2D/WIC and converts the premultiplied 32bpp PBGRA bytes into an HICON.
pub fn build_drop_hicon(engine: &D2DEngine, light_taskbar: bool, active: bool) -> Result<HICON, String> {
    let size_px = 32u32;
    let pal = Palette::light();
    let stroke_alpha = if light_taskbar { 0.45 } else { 0.92 };
    let surf = render_offscreen(engine, size_px as f32, size_px as f32, 1.0, |p| {
        p.clear(Rgba::hex_alpha(0x000000, 0.0));
        let st = if active { BuddyState::Working } else { BuddyState::Idle };
        p.draw_drop_mark(2.0, 2.0, 28.0, st, &pal, stroke_alpha);
        if active {
            p.fill_circle(25.0, 25.0, 5.5, pal.live);
            p.stroke_circle(25.0, 25.0, 5.5, Rgba::hex(0xFFFFFF), 1.2);
        }
    })?;
    let pbgra = surf.copy_pbgra_bytes()?;
    hicon_from_pbgra(size_px, size_px, &pbgra)
}

fn hicon_from_pbgra(w: u32, h: u32, pbgra: &[u8]) -> Result<HICON, String> {
    let expected = (w * h * 4) as usize;
    if pbgra.len() < expected {
        return Err("tray icon pixel buffer too small".into());
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut std::ffi::c_void = ptr::null_mut();
    let hbm_color = unsafe {
        CreateDIBSection(Some(HDC::default()), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| format!("CreateDIBSection: {e}"))?
    };
    if bits.is_null() {
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbm_color.0));
        }
        return Err("CreateDIBSection returned null bits".into());
    }
    unsafe {
        ptr::copy_nonoverlapping(pbgra.as_ptr(), bits.cast::<u8>(), expected);
    }
    let hbm_mask = unsafe { CreateBitmap(w as i32, h as i32, 1, 1, None) };
    let info = ICONINFO {
        fIcon: BOOL(1),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };
    let res = unsafe { CreateIconIndirect(&info).map_err(|e| format!("CreateIconIndirect: {e}")) };
    unsafe {
        let _ = DeleteObject(HGDIOBJ(hbm_color.0));
        if !hbm_mask.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
        }
    }
    res
}
