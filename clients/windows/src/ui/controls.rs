//! Reusable Direct2D controls + Win32 DPI-aware interactive window host
//! shared by Command Box, Onboarding, Settings, History, and Disclosure.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetSystemMetrics,
    GetWindowRect, HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IDC_IBEAM, IDI_APPLICATION, IMAGE_ICON, IsZoomed,
    KillTimer, LR_DEFAULTCOLOR, LR_SHARED, LoadCursorW, LoadIconW, LoadImageW, MINMAXINFO, PostMessageW,
    RegisterClassW, SIZE_MINIMIZED, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SW_HIDE, SW_MAXIMIZE, SW_RESTORE,
    SW_SHOW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE,
    WDA_NONE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND,
    WM_GETMINMAXINFO, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_SETCURSOR, WM_SETICON, WM_SIZE, WM_TIMER, WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU,
    WS_THICKFRAME,
};
use windows::core::{PCWSTR, w};

use super::render::{
    D2DEngine, FRect, FontSpec, FontWeight, HitMap, IconKind, Painter, RenderSurface, TextAlign, TextFieldState,
    clipboard_get_text, clipboard_set_text,
};
use super::theme::{Palette, Rgba, ThemeMode, font, radius};

const UI_WND_CLASS: PCWSTR = w!("VoxisUiWindowClass");
const CARET_TIMER_ID: usize = 77;
const APP_ICON_RES_ID: PCWSTR = PCWSTR(std::ptr::without_provenance(1));

#[derive(Debug, Clone)]
pub struct InteractionState {
    pub hover_id: Option<String>,
    pub pressed_id: Option<String>,
    pub scroll_y: f32,
    pub content_h: f32,
    pub caret_visible: bool,
    pub anim_time: f64,
}

impl Default for InteractionState {
    fn default() -> Self {
        Self {
            hover_id: None,
            pressed_id: None,
            scroll_y: 0.0,
            content_h: 0.0,
            caret_visible: true,
            anim_time: 0.0,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ViewEvent {
    Click {
        id: &'static str,
        arg: String,
        x_dip: f32,
        y_dip: f32,
    },
    KeyDown {
        vk: u32,
        ctrl: bool,
        shift: bool,
        alt: bool,
    },
    Char {
        ch: char,
    },
    Closed,
    LostFocus,
}

pub fn render_offscreen(
    engine: &D2DEngine,
    width_dip: f32,
    height_dip: f32,
    scale: f32,
    draw: impl FnOnce(&Painter<'_>),
) -> Result<RenderSurface, String> {
    let w_px = (width_dip * scale).ceil().max(1.0) as u32;
    let h_px = (height_dip * scale).ceil().max(1.0) as u32;
    let surface = engine.create_surface(w_px, h_px, scale)?;
    surface.begin_draw();
    let painter = Painter::new(engine, &surface);
    draw(&painter);
    surface.end_draw()?;
    Ok(surface)
}

// ============================================================================
// Reusable Direct2D Vector Controls (Light/Dark + High Contrast safe)
// ============================================================================

pub fn paint_card(p: &Painter<'_>, pal: &Palette, rect: FRect, rad: f32, sunken: bool, accent_border: Option<Rgba>) {
    let fill = if sunken { pal.surface_raised } else { pal.surface };
    p.fill_rounded_rect(rect, rad, fill);
    if let Some(bc) = accent_border {
        p.stroke_rounded_rect(rect, rad, bc, if pal.high_contrast { 2.0 } else { 1.0 });
    } else if pal.mode == ThemeMode::Dark {
        p.stroke_rounded_rect(rect, rad, Rgba::hex_alpha(0xFFFFFF, 0.11), 0.85);
    } else {
        p.stroke_rounded_rect(rect, rad, pal.hairline, if pal.high_contrast { 1.25 } else { 0.75 });
    }
}

pub fn paint_divider(p: &Painter<'_>, pal: &Palette, x: f32, y: f32, w: f32) {
    p.draw_line(x, y, x + w, y, pal.hairline, 1.0, false);
}

pub fn paint_section_header(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    x: f32,
    y: f32,
    w: f32,
    title: &str,
    trailing: Option<(&str, &'static str, &str)>, // (label, hit_id, hit_arg)
) -> f32 {
    p.draw_text(
        title,
        FRect::new(x, y, w - 90.0, 16.0),
        FontSpec::ui(font::CAPTION, FontWeight::Semibold),
        pal.ink_muted,
        TextAlign::Leading,
        true,
        false,
    );
    if let Some((lbl, id, arg)) = trailing {
        let tw = (lbl.chars().count() as f32 * 6.5).max(36.0) + 8.0;
        let rx = x + w - tw;
        let r = FRect::new(rx, y - 1.0, tw, 18.0);
        paint_link_button(p, pal, hits, r, lbl, id, arg, false);
    }
    y + 18.0
}

pub fn paint_primary_button(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    rect: FRect,
    label: &str,
    id: &'static str,
    arg: &str,
    disabled: bool,
    hovered: bool,
) {
    let bg = if disabled {
        pal.surface_raised
    } else if hovered {
        pal.accent_hi
    } else {
        pal.accent_btn
    };
    let fg = if disabled { pal.ink_subtle } else { Rgba::hex(0xFFFFFF) };
    p.fill_rounded_rect(rect, radius::BUTTON, bg);
    if pal.high_contrast || disabled {
        p.stroke_rounded_rect(rect, radius::BUTTON, if disabled { pal.hairline } else { pal.ink }, 1.0);
    }
    p.draw_text(
        label,
        rect,
        FontSpec::ui(font::LABEL, FontWeight::Medium),
        fg,
        TextAlign::Center,
        true,
        false,
    );
    if !disabled {
        hits.push(id, arg, rect);
    }
}

pub fn paint_secondary_button(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    rect: FRect,
    label: &str,
    icon: Option<IconKind>,
    id: &'static str,
    arg: &str,
    disabled: bool,
    hovered: bool,
) {
    let bg = if disabled || hovered {
        pal.surface_raised
    } else {
        pal.surface
    };
    p.fill_rounded_rect(rect, radius::BUTTON, bg);
    p.stroke_rounded_rect(
        rect,
        radius::BUTTON,
        if hovered && !disabled {
            pal.ink_muted
        } else {
            pal.hairline_strong
        },
        if pal.high_contrast { 1.5 } else { 0.85 },
    );
    let fg = if disabled { pal.ink_subtle } else { pal.ink };
    if let Some(ic) = icon {
        let icon_x = rect.x + 10.0;
        let icon_y = rect.y + (rect.h - 12.0) * 0.5;
        p.draw_icon(ic, FRect::new(icon_x, icon_y, 12.0, 12.0), fg);
        p.draw_text(
            label,
            FRect::new(rect.x + 25.0, rect.y, rect.w - 31.0, rect.h),
            FontSpec::ui(font::LABEL, FontWeight::Medium),
            fg,
            TextAlign::Leading,
            true,
            false,
        );
    } else {
        p.draw_text(
            label,
            rect,
            FontSpec::ui(font::LABEL, FontWeight::Medium),
            fg,
            TextAlign::Center,
            true,
            false,
        );
    }
    if !disabled {
        hits.push(id, arg, rect);
    }
}

pub fn paint_link_button(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    rect: FRect,
    label: &str,
    id: &'static str,
    arg: &str,
    accent: bool,
) {
    let c = if accent { pal.accent_text } else { pal.ink_muted };
    p.draw_text(
        label,
        rect,
        FontSpec::ui(font::CALLOUT, FontWeight::Medium),
        c,
        TextAlign::Center,
        true,
        false,
    );
    hits.push(id, arg, rect);
}

pub fn paint_switch(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    x: f32,
    y: f32,
    on: bool,
    id: &'static str,
    arg: &str,
    disabled: bool,
) {
    let w = 34.0;
    let h = 18.0;
    let rect = FRect::new(x, y, w, h);
    if !disabled && on && pal.mode == ThemeMode::Dark {
        p.fill_rounded_rect(rect.inset(-1.5, -1.5), h * 0.5 + 1.5, Rgba::hex_alpha(0x38BDF8, 0.20));
        let stops = [(0.0, Rgba::hex(0x0284C7)), (1.0, Rgba::hex(0x38BDF8))];
        p.fill_gradient_rect_stops(rect, h * 0.5, &stops, rect.x + rect.w, rect.y);
    } else {
        let track = if disabled {
            pal.surface_raised
        } else if on {
            pal.accent
        } else if pal.mode == ThemeMode::Dark {
            Rgba::hex(0x161E2B)
        } else {
            pal.hairline_strong
        };
        p.fill_rounded_rect(rect, h * 0.5, track);
        if pal.mode == ThemeMode::Dark && !on && !disabled {
            p.stroke_rounded_rect(rect, h * 0.5, Rgba::hex_alpha(0xFFFFFF, 0.16), 0.85);
        }
    }
    if pal.high_contrast {
        p.stroke_rounded_rect(rect, h * 0.5, pal.ink, 1.0);
    }
    let knob_x = if on { x + w - 9.0 } else { x + 9.0 };
    p.fill_circle(
        knob_x,
        y + h * 0.5,
        6.5,
        if on || pal.mode != ThemeMode::Dark {
            Rgba::hex(0xFFFFFF)
        } else {
            Rgba::hex(0xD1D5DB)
        },
    );
    if !disabled {
        hits.push(id, arg, FRect::new(x - 4.0, y - 4.0, w + 8.0, h + 8.0));
    }
}

pub fn paint_segmented(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    rect: FRect,
    options: &[(&str, &str, bool)], // (arg, label, enabled)
    selected_arg: &str,
    id: &'static str,
) {
    let dark = pal.mode == ThemeMode::Dark;
    let outer_rad = radius::SEGMENT;
    if dark {
        p.fill_rounded_rect(rect, outer_rad, Rgba::hex(0x06090F));
        p.stroke_rounded_rect(rect, outer_rad, Rgba::hex_alpha(0xFFFFFF, 0.13), 0.85);
    } else {
        p.fill_rounded_rect(rect, outer_rad, pal.surface_raised);
        p.stroke_rounded_rect(rect, outer_rad, pal.hairline, 0.75);
    }
    if options.is_empty() {
        return;
    }
    let pad = 4.0;
    let seg_w = (rect.w - pad * 2.0) / options.len() as f32;
    for (idx, &(arg, label, enabled)) in options.iter().enumerate() {
        let sr = FRect::new(
            rect.x + pad + idx as f32 * seg_w,
            rect.y + pad,
            seg_w,
            rect.h - pad * 2.0,
        );
        let active = arg == selected_arg;
        if active {
            let sr_rad = (outer_rad - pad).max(4.0);
            if dark {
                let fill_stops = [
                    (0.0, Rgba::hex_alpha(0x0891B2, 0.24)),
                    (0.55, Rgba::hex_alpha(0x2563EB, 0.20)),
                    (1.0, Rgba::hex_alpha(0x7C3AED, 0.26)),
                ];
                p.fill_gradient_rect_stops(sr, sr_rad, &fill_stops, sr.x + sr.w, sr.y + sr.h);
                p.stroke_voxis_border(sr, sr_rad, pal, 1.15, 0.92, false);
            } else {
                p.fill_rounded_rect(sr, sr_rad, pal.surface);
                p.stroke_rounded_rect(sr, sr_rad, pal.hairline_strong, 0.75);
            }
        }
        let fg = if !enabled {
            pal.ink_subtle
        } else if active {
            pal.ink
        } else {
            pal.ink_muted
        };
        p.draw_text(
            label,
            sr,
            FontSpec::ui(
                font::CAPTION,
                if active {
                    FontWeight::Medium
                } else {
                    FontWeight::Regular
                },
            ),
            fg,
            TextAlign::Center,
            true,
            false,
        );
        if enabled {
            hits.push(id, arg, sr);
        }
    }
}

pub fn paint_keycap(p: &Painter<'_>, pal: &Palette, x: f32, y: f32, text: &str, small: bool) -> f32 {
    let h = if small { 20.0 } else { 24.0 };
    let pad = if small { 6.0 } else { 8.0 };
    let fsize = if small { font::CAPTION } else { font::LABEL };
    let (tw, _) = p
        .engine
        .measure_text(text, FontSpec::mono(fsize, FontWeight::Medium), 300.0, false);
    let w = (tw + pad * 2.0).max(if small { 24.0 } else { 32.0 });
    let r = FRect::new(x, y, w, h);
    p.fill_rounded_rect(r, radius::KEYCAP, pal.surface);
    p.stroke_rounded_rect(r, radius::KEYCAP, pal.hairline_strong, 0.9);
    p.draw_text(
        text,
        r,
        FontSpec::mono(fsize, FontWeight::Medium),
        pal.ink,
        TextAlign::Center,
        true,
        false,
    );
    w
}

pub fn paint_picker_pill(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    rect: FRect,
    text: &str,
    id: &'static str,
    arg: &str,
    placeholder: bool,
) {
    p.fill_rounded_rect(rect, radius::FIELD, pal.surface);
    p.stroke_rounded_rect(rect, radius::FIELD, pal.hairline_strong, 0.85);
    p.draw_text(
        text,
        FRect::new(rect.x + 10.0, rect.y, (rect.w - 28.0).max(20.0), rect.h),
        FontSpec::ui(font::BODY, FontWeight::Regular),
        if placeholder { pal.ink_subtle } else { pal.ink },
        TextAlign::Leading,
        true,
        false,
    );
    p.draw_icon(
        IconKind::ChevronDown,
        FRect::new(rect.x + rect.w - 18.0, rect.y + (rect.h - 10.0) * 0.5, 10.0, 10.0),
        pal.ink_muted,
    );
    hits.push(id, arg, rect);
}

pub fn paint_dropdown_menu(
    p: &Painter<'_>,
    pal: &Palette,
    hits: &mut HitMap,
    anchor: FRect,
    items: &[(&str, &str)], // (value, label)
    selected: &str,
    hit_id: &'static str,
) {
    let item_h = 26.0;
    let max_vis = items.len().min(8);
    let h = (max_vis as f32 * item_h + 8.0).max(32.0);
    let menu = FRect::new(anchor.x, anchor.y + anchor.h + 4.0, anchor.w.max(180.0), h);
    p.fill_rounded_rect(
        FRect::new(menu.x, menu.y + 2.0, menu.w, menu.h),
        radius::FIELD,
        Rgba::hex_alpha(0x000000, 0.14),
    );
    p.fill_rounded_rect(menu, radius::FIELD, pal.surface);
    p.stroke_rounded_rect(menu, radius::FIELD, pal.hairline_strong, 1.0);
    for (idx, &(val, label)) in items.iter().take(max_vis).enumerate() {
        let ir = FRect::new(menu.x + 4.0, menu.y + 4.0 + idx as f32 * item_h, menu.w - 8.0, item_h);
        if val == selected {
            p.fill_rounded_rect(ir, 5.0, pal.accent_soft);
            p.draw_icon(
                IconKind::Check,
                FRect::new(ir.x + 6.0, ir.y + 7.0, 12.0, 12.0),
                pal.accent,
            );
        }
        p.draw_text(
            label,
            FRect::new(ir.x + 22.0, ir.y, ir.w - 28.0, ir.h),
            FontSpec::ui(font::BODY, FontWeight::Regular),
            pal.ink,
            TextAlign::Leading,
            true,
            false,
        );
        hits.push(hit_id, val, ir);
    }
}

pub fn paint_step_glyph(
    p: &Painter<'_>,
    pal: &Palette,
    cx: f32,
    cy: f32,
    status: super::store::StepStatus,
    _time: f64,
) {
    use super::store::StepStatus;
    match status {
        StepStatus::Todo => {
            p.stroke_circle(cx, cy, 4.0, pal.hairline_strong, 1.2);
        }
        StepStatus::Active => {
            p.fill_circle(cx, cy, 5.5, pal.accent.with_alpha(0.22));
            p.fill_circle(cx, cy, 3.2, pal.accent);
        }
        StepStatus::Waiting => {
            p.fill_circle(cx, cy, 5.0, pal.accent.with_alpha(0.22));
            p.fill_circle(cx, cy, 3.0, pal.accent);
        }
        StepStatus::Done => {
            if pal.mode == ThemeMode::Dark {
                p.fill_circle(cx, cy, 6.5, Rgba::hex(0x22C5EE));
                p.draw_icon(
                    IconKind::Check,
                    FRect::new(cx - 4.2, cy - 4.2, 8.4, 8.4),
                    Rgba::hex(0x04080E),
                );
            } else {
                p.fill_circle(cx, cy, 6.0, pal.live.with_alpha(0.16));
                p.draw_icon(IconKind::Check, FRect::new(cx - 4.5, cy - 4.5, 9.0, 9.0), pal.live);
            }
        }
        StepStatus::Failed => {
            p.fill_circle(cx, cy, 6.0, pal.danger.with_alpha(0.16));
            p.draw_icon(IconKind::Close, FRect::new(cx - 4.0, cy - 4.0, 8.0, 8.0), pal.danger);
        }
    }
}

pub fn paint_hatch_rect(p: &Painter<'_>, pal: &Palette, rect: FRect) {
    p.fill_rounded_rect(rect, 2.0, pal.accent.with_alpha(0.24));
    let mut x = rect.x - rect.h;
    while x < rect.x + rect.w {
        let sx = x.max(rect.x);
        let ex = (x + rect.h).min(rect.x + rect.w);
        if ex > sx {
            let sy = rect.y + rect.h - (sx - x);
            let ey = rect.y + rect.h - (ex - x);
            p.draw_line(sx, sy, ex, ey, pal.accent, 1.4, false);
        }
        x += 4.5;
    }
}

pub fn paint_scrollbar(p: &Painter<'_>, pal: &Palette, x: f32, y: f32, h: f32, scroll_y: f32, content_h: f32) {
    if content_h <= h + 1.0 {
        return;
    }
    let ratio = (h / content_h).clamp(0.08, 1.0);
    let thumb_h = (h * ratio).max(24.0);
    let max_scroll = (content_h - h).max(1.0);
    let thumb_y = y + (scroll_y / max_scroll).clamp(0.0, 1.0) * (h - thumb_h);
    p.fill_rounded_rect(
        FRect::new(x, thumb_y, 4.0, thumb_h),
        2.0,
        pal.ink_subtle.with_alpha(0.45),
    );
}

// ============================================================================
// Win32 UI Window Host (DPI-aware, DWM rounded, Double-buffered Direct2D)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowChrome {
    PopupFlyout,
    StandardTool,
    MainApp,
}

fn window_styles(chrome: WindowChrome) -> (WINDOW_EX_STYLE, WINDOW_STYLE) {
    match chrome {
        WindowChrome::PopupFlyout => (WS_EX_TOPMOST | WS_EX_TOOLWINDOW, WS_POPUP | WS_CLIPCHILDREN),
        WindowChrome::StandardTool => (
            WINDOW_EX_STYLE::default(),
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_THICKFRAME | WS_CLIPCHILDREN,
        ),
        WindowChrome::MainApp => (WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN),
    }
}

fn load_app_icon(hinst: HINSTANCE, small: bool) -> HICON {
    let (cx, cy) = unsafe {
        if small {
            (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON))
        } else {
            (GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON))
        }
    };
    if let Ok(h) = unsafe {
        LoadImageW(
            Some(hinst),
            APP_ICON_RES_ID,
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR | LR_SHARED,
        )
    } {
        return HICON(h.0);
    }
    if let Ok(icon) = unsafe { LoadIconW(Some(hinst), APP_ICON_RES_ID) } {
        return icon;
    }
    unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() }
}

type PaintCallback = Box<dyn FnMut(&Painter<'_>, &Palette, &mut HitMap, f32, f32, &mut InteractionState)>;
type EventCallback = Box<dyn FnMut(ViewEvent) -> bool>; // returns true if repaint needed

struct WindowEntry {
    hwnd: HWND,
    engine: Rc<D2DEngine>,
    chrome: WindowChrome,
    surface: Option<RenderSurface>,
    hits: HitMap,
    interaction: InteractionState,
    scale: f32,
    width_dip: f32,
    height_dip: f32,
    close_hides: bool,
    capture_excluded: bool,
    on_paint: PaintCallback,
    on_event: EventCallback,
}

thread_local! {
    static CLASS_REGISTERED: RefCell<bool> = const { RefCell::new(false) };
    static UI_WINDOWS: RefCell<HashMap<isize, Rc<RefCell<WindowEntry>>>> = RefCell::new(HashMap::new());
}

fn ensure_ui_class() -> Result<(), String> {
    CLASS_REGISTERED.with(|r| {
        if *r.borrow() {
            return Ok(());
        }
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(ui_wnd_proc),
            hInstance: hinst.into(),
            hIcon: load_app_icon(hinst.into(), false),
            lpszClassName: UI_WND_CLASS,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }
        *r.borrow_mut() = true;
        Ok(())
    })
}

pub struct UiWindow {
    hwnd: HWND,
    entry: Rc<RefCell<WindowEntry>>,
}

impl UiWindow {
    pub fn create(
        engine: Rc<D2DEngine>,
        title: &str,
        width_dip: f32,
        height_dip: f32,
        chrome: WindowChrome,
        close_hides: bool,
        on_paint: PaintCallback,
        on_event: EventCallback,
    ) -> Result<Self, String> {
        ensure_ui_class()?;
        let title_w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        let (ex_style, style) = window_styles(chrome);
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                UI_WND_CLASS,
                PCWSTR(title_w.as_ptr()),
                style,
                120,
                120,
                width_dip.ceil() as i32,
                height_dip.ceil() as i32,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .map_err(|e| format!("CreateWindowExW failed: {e}"))?
        };
        let big_icon = load_app_icon(hinst.into(), false);
        let small_icon = load_app_icon(hinst.into(), true);
        unsafe {
            if !big_icon.is_invalid() {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_BIG as usize)),
                    Some(LPARAM(big_icon.0 as isize)),
                );
            }
            if !small_icon.is_invalid() {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    Some(WPARAM(ICON_SMALL as usize)),
                    Some(LPARAM(small_icon.0 as isize)),
                );
            }
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };

        // Apply Windows 11 DWM rounded corners & obsidian dark frame sync
        let is_hc = super::theme::is_high_contrast();
        let dark_val: i32 = if is_hc {
            i32::from(!super::theme::apps_use_light_theme())
        } else {
            1
        };
        let corner_val = DWMWCP_ROUND;
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark_val).cast(),
                size_of::<i32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corner_val).cast(),
                size_of_val(&corner_val) as u32,
            );
            if !is_hc {
                // DWMWA_BORDER_COLOR = 34, DWMWA_CAPTION_COLOR = 35 (Win11+; ignored on Win10)
                let border_color: u32 = 0x0026_1D14; // BGR for #141D26
                let caption_color: u32 = 0x000C_0806; // BGR for #06080C
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWINDOWATTRIBUTE(34),
                    (&raw const border_color).cast(),
                    size_of::<u32>() as u32,
                );
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWINDOWATTRIBUTE(35),
                    (&raw const caption_color).cast(),
                    size_of::<u32>() as u32,
                );
            }
        }

        let entry = Rc::new(RefCell::new(WindowEntry {
            hwnd,
            engine,
            chrome,
            surface: None,
            hits: HitMap::default(),
            interaction: InteractionState::default(),
            scale,
            width_dip,
            height_dip,
            close_hides,
            capture_excluded: false,
            on_paint,
            on_event,
        }));
        UI_WINDOWS.with(|m| m.borrow_mut().insert(hwnd.0 as isize, entry.clone()));
        let w = Self { hwnd, entry };
        w.resize_dip(width_dip, height_dip);
        unsafe {
            SetTimer(Some(hwnd), CARET_TIMER_ID, 530, None);
        }
        Ok(w)
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_visible(&self) -> bool {
        unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(self.hwnd).as_bool() }
    }

    pub fn is_maximized(&self) -> bool {
        unsafe { IsZoomed(self.hwnd).as_bool() }
    }

    pub fn toggle_maximize(&self) {
        let cmd = if self.is_maximized() { SW_RESTORE } else { SW_MAXIMIZE };
        unsafe {
            let _ = ShowWindow(self.hwnd, cmd);
        }
    }

    pub fn resize_dip(&self, width_dip: f32, height_dip: f32) {
        let (scale, chrome) = {
            let mut g = self.entry.borrow_mut();
            let dpi = unsafe { GetDpiForWindow(self.hwnd) };
            let sc = if dpi == 0 { g.scale } else { dpi as f32 / 96.0 };
            if (g.width_dip - width_dip).abs() < 0.5
                && (g.height_dip - height_dip).abs() < 0.5
                && (g.scale - sc).abs() < 0.001
                && g.surface.is_some()
            {
                return;
            }
            g.scale = sc;
            g.width_dip = width_dip;
            g.height_dip = height_dip;
            (sc, g.chrome)
        };
        let cw = (width_dip * scale).round() as i32;
        let ch = (height_dip * scale).round() as i32;
        let (w_px, h_px) = if chrome == WindowChrome::PopupFlyout {
            (cw, ch)
        } else {
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: cw,
                bottom: ch,
            };
            let (ex_style, style) = window_styles(chrome);
            let dpi = (scale * 96.0).round() as u32;
            unsafe {
                let _ = AdjustWindowRectExForDpi(&mut rc, style, false, ex_style, dpi);
            }
            (rc.right - rc.left, rc.bottom - rc.top)
        };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                0,
                0,
                w_px,
                h_px,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub fn show_centered(&self) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        let mut cursor = POINT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor);
        }
        let work = work_area_for_point(cursor);
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        let x = work.left + ((work.right - work.left - w) / 2).max(0);
        let y = work.top + ((work.bottom - work.top - h) / 2).max(0);
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn show_anchored_near_tray(&self, activate: bool) {
        let mut cursor = POINT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor);
        }
        let work = work_area_for_point(cursor);
        let (scale, w_dip, h_dip) = {
            let g = self.entry.borrow();
            (g.scale, g.width_dip, g.height_dip)
        };
        let margin = (12.0 * scale).round() as i32;
        let max_h = ((work.bottom - work.top) - margin * 2).max(200);
        let w_px = (w_dip * scale).round() as i32;
        let h_px = ((h_dip * scale).round() as i32).min(max_h);
        let x = (work.right - w_px - margin).max(work.left + margin);
        let y = (work.bottom - h_px - margin).max(work.top + margin);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                x,
                y,
                w_px,
                h_px,
                if activate {
                    SWP_NOZORDER
                } else {
                    SWP_NOZORDER | SWP_NOACTIVATE
                },
            );
            let _ = ShowWindow(self.hwnd, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
            if activate {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn set_capture_excluded(&self, excluded: bool) {
        {
            let mut g = self.entry.borrow_mut();
            if g.capture_excluded == excluded {
                return;
            }
            g.capture_excluded = excluded;
        }
        unsafe {
            let _ = SetWindowDisplayAffinity(self.hwnd, if excluded { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
        }
    }

    pub fn set_scroll_y(&self, scroll: f32) {
        self.entry.borrow_mut().interaction.scroll_y = scroll.max(0.0);
    }

    pub fn step_anim(&self, dt: f64) {
        self.entry.borrow_mut().interaction.anim_time += dt;
    }

    pub fn capture_png(&self, out_path: &std::path::Path) -> Result<(), String> {
        let mut g = self.entry.borrow_mut();
        render_window_surface(&mut g)?;
        if let Some(surf) = &g.surface {
            surf.save_png(&g.engine, out_path)?;
        }
        Ok(())
    }
}

impl Drop for UiWindow {
    fn drop(&mut self) {
        UI_WINDOWS.with(|m| m.borrow_mut().remove(&(self.hwnd.0 as isize)));
        unsafe {
            let _ = KillTimer(Some(self.hwnd), CARET_TIMER_ID);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn work_area_for_point(pt: POINT) -> RECT {
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
        return mi.rcWork;
    }
    RECT {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 800,
    }
}

fn render_window_surface(g: &mut WindowEntry) -> Result<(), String> {
    let mut cr = RECT::default();
    unsafe {
        let _ = GetClientRect(g.hwnd, &mut cr);
    }
    let w_px = (cr.right - cr.left).max((g.width_dip * g.scale).round() as i32).max(1) as u32;
    let h_px = (cr.bottom - cr.top).max((g.height_dip * g.scale).round() as i32).max(1) as u32;
    let recreate = match &g.surface {
        Some(s) => s.width_px != w_px || s.height_px != h_px || (s.scale - g.scale).abs() > 0.01,
        None => true,
    };
    if recreate {
        g.surface = Some(g.engine.create_surface(w_px, h_px, g.scale)?);
    }
    let w_dip = w_px as f32 / g.scale;
    let h_dip = h_px as f32 / g.scale;
    let pal = Palette::detect();
    let surf = g.surface.as_ref().ok_or("no window surface")?;
    surf.begin_draw();
    let painter = Painter::new(&g.engine, surf);
    g.hits.clear();
    (g.on_paint)(&painter, &pal, &mut g.hits, w_dip, h_dip, &mut g.interaction);
    surf.end_draw()
}

pub fn handle_text_key(tf: &mut TextFieldState, vk: u32, ctrl: bool) -> bool {
    match vk {
        0x25 => {
            tf.move_left();
            true
        }
        0x27 => {
            tf.move_right();
            true
        }
        0x24 => {
            tf.move_home();
            true
        }
        0x23 => {
            tf.move_end();
            true
        }
        0x08 => {
            tf.backspace();
            true
        }
        0x2E => {
            tf.delete_forward();
            true
        }
        0x43 if ctrl => {
            if !tf.password && !tf.text.is_empty() {
                clipboard_set_text(&tf.text);
            }
            false
        }
        0x58 if ctrl => {
            if !tf.password && !tf.text.is_empty() {
                clipboard_set_text(&tf.text);
                tf.set_text("");
                return true;
            }
            false
        }
        0x56 if ctrl => {
            if let Some(p) = clipboard_get_text() {
                let clean: String = p.chars().filter(|c| *c != '\r' && *c != '\n').collect();
                tf.insert_str(&clean);
                return true;
            }
            false
        }
        _ => false,
    }
}

pub fn handle_text_char(tf: &mut TextFieldState, ch: char) -> bool {
    if ch.is_control() {
        return false;
    }
    tf.insert_char(ch);
    true
}

unsafe extern "system" fn ui_wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let entry = UI_WINDOWS.with(|m| m.borrow().get(&(hwnd.0 as isize)).cloned());
    let Some(entry) = entry else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            {
                let mut g = entry.borrow_mut();
                if render_window_surface(&mut g).is_ok()
                    && let Some(surf) = &g.surface
                {
                    surf.blit_to_hdc(hdc);
                }
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let res = unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            let g = entry.borrow();
            if matches!(g.chrome, WindowChrome::MainApp | WindowChrome::StandardTool) && lparam.0 != 0 {
                let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                mmi.ptMinTrackSize.x = (420.0 * g.scale).round() as i32;
                mmi.ptMinTrackSize.y = (460.0 * g.scale).round() as i32;
            }
            res
        }
        WM_SIZE => {
            let w_px = (lparam.0 & 0xFFFF) as u16 as u32;
            let h_px = ((lparam.0 >> 16) & 0xFFFF) as u16 as u32;
            if wparam.0 != SIZE_MINIMIZED as usize && w_px > 0 && h_px > 0 {
                let mut g = entry.borrow_mut();
                let sc = g.scale.max(0.1);
                g.width_dip = w_px as f32 / sc;
                g.height_dip = h_px as f32 / sc;
                let size_changed = match &g.surface {
                    Some(s) => s.width_px != w_px || s.height_px != h_px,
                    None => false,
                };
                if size_changed {
                    g.surface = None;
                }
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            if new_dpi > 0 {
                let suggested = unsafe { &*(lparam.0 as *const RECT) };
                entry.borrow_mut().scale = new_dpi as f32 / 96.0;
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let mut g = entry.borrow_mut();
            let x_dip = x_px / g.scale;
            let y_dip = y_px / g.scale;
            let next_hover = g.hits.hit_test(x_dip, y_dip).map(|(id, arg)| format!("{id}:{arg}"));
            if g.interaction.hover_id != next_hover {
                g.interaction.hover_id = next_hover;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let mut pt = POINT::default();
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
            }
            let g = entry.borrow();
            let hit = g.hits.hit_test(pt.x as f32 / g.scale, pt.y as f32 / g.scale);
            let cursor_id = match hit {
                Some((id, _)) if id.starts_with("field_") => IDC_IBEAM,
                Some(_) => IDC_HAND,
                None => IDC_ARROW,
            };
            unsafe {
                if let Ok(hc) = LoadCursorW(None, cursor_id) {
                    SetCursor(Some(hc));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let mut g = entry.borrow_mut();
            let x_dip = x_px / g.scale;
            let y_dip = y_px / g.scale;
            g.interaction.pressed_id = g.hits.hit_test(x_dip, y_dip).map(|(id, arg)| format!("{id}:{arg}"));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
            let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let event_to_send = {
                let mut g = entry.borrow_mut();
                g.interaction.pressed_id = None;
                let x_dip = x_px / g.scale;
                let y_dip = y_px / g.scale;
                g.hits.hit_test(x_dip, y_dip).map(|(id, arg)| ViewEvent::Click {
                    id,
                    arg: arg.to_string(),
                    x_dip,
                    y_dip,
                })
            };
            if let Some(ev) = event_to_send {
                let dirty = (entry.borrow_mut().on_event)(ev);
                if dirty {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let mut g = entry.borrow_mut();
            let h_dip = g.height_dip;
            let max_scroll = (g.interaction.content_h - h_dip).max(0.0);
            g.interaction.scroll_y = (g.interaction.scroll_y - delta * 0.4).clamp(0.0, max_scroll);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
            let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
            let alt = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
            let dirty = (entry.borrow_mut().on_event)(ViewEvent::KeyDown { vk, ctrl, shift, alt });
            if dirty {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_CHAR => {
            let code = wparam.0 as u32;
            if let Some(ch) = char::from_u32(code) {
                let dirty = (entry.borrow_mut().on_event)(ViewEvent::Char { ch });
                if dirty {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == CARET_TIMER_ID {
                let mut g = entry.borrow_mut();
                g.interaction.caret_visible = !g.interaction.caret_visible;
                g.interaction.anim_time += 0.53;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let is_popup = entry.borrow().chrome == WindowChrome::PopupFlyout;
            if is_popup {
                let dirty = (entry.borrow_mut().on_event)(ViewEvent::LostFocus);
                if dirty {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let hide = entry.borrow().close_hides;
            if hide {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                let _ = (entry.borrow_mut().on_event)(ViewEvent::Closed);
            } else {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = PostMessageW(None, 0, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub fn format_vk_shortcut(vk: u32, ctrl: bool, shift: bool, alt: bool, win: bool) -> Option<String> {
    if matches!(vk, 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C) {
        return None;
    }
    let key_name = match vk {
        0x20 => "space".to_string(),
        0x1B => "esc".to_string(),
        0x0D => "return".to_string(),
        0x09 => "tab".to_string(),
        0x26 => "up".to_string(),
        0x28 => "down".to_string(),
        0x25 => "left".to_string(),
        0x27 => "right".to_string(),
        0x70..=0x87 => format!("f{}", vk - 0x6F),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x41..=0x5A => (((vk as u8) as char).to_ascii_lowercase()).to_string(),
        _ => return None,
    };
    let mut parts = Vec::new();
    if ctrl {
        parts.push("ctrl".to_string());
    }
    if alt {
        parts.push("alt".to_string());
    }
    if shift {
        parts.push("shift".to_string());
    }
    if win {
        parts.push("win".to_string());
    }
    parts.push(key_name);
    Some(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

    #[test]
    fn embedded_app_icon_resource_loads_in_unit_test_binary() {
        let hinst = unsafe { GetModuleHandleW(None).expect("GetModuleHandleW") };
        let icon = unsafe { LoadIconW(Some(hinst.into()), APP_ICON_RES_ID) }
            .expect("LoadIconW should load embedded resource ID 1");
        assert!(!icon.is_invalid(), "embedded HICON must be non-null");
    }

    #[test]
    fn window_styles_match_chrome_variants() {
        let (ex_pop, st_pop) = window_styles(WindowChrome::PopupFlyout);
        assert_eq!(ex_pop, WS_EX_TOPMOST | WS_EX_TOOLWINDOW);
        assert_eq!(st_pop, WS_POPUP | WS_CLIPCHILDREN);

        let (ex_tool, st_tool) = window_styles(WindowChrome::StandardTool);
        assert_eq!(ex_tool, WINDOW_EX_STYLE::default());
        assert_eq!(
            st_tool,
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_THICKFRAME | WS_CLIPCHILDREN
        );

        let (ex_main, st_main) = window_styles(WindowChrome::MainApp);
        assert_eq!(ex_main, WS_EX_APPWINDOW);
        assert_eq!(st_main, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN);
    }

    #[test]
    fn main_app_window_minmax_size_and_reflow() {
        let _ = unsafe {
            windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED)
        };
        let engine = Rc::new(D2DEngine::new().expect("D2DEngine::new"));
        let win = UiWindow::create(
            engine.clone(),
            "Voxis Test MainApp",
            720.0,
            600.0,
            WindowChrome::MainApp,
            true,
            Box::new(|p, pal, _hits, w, h, _| {
                p.fill_rect(FRect::new(0.0, 0.0, w, h), pal.surface);
            }),
            Box::new(|_| false),
        )
        .expect("UiWindow::create(MainApp)");

        assert!(!win.is_maximized());

        // Populate offscreen surface at initial size, then simulate WM_SIZE reflow
        {
            let mut g = win.entry.borrow_mut();
            g.surface = Some(engine.create_surface(640, 480, g.scale).expect("create_surface"));
        }
        let scale = win.entry.borrow().scale;
        let new_w_px = 1024u32;
        let new_h_px = 768u32;
        let lp = LPARAM(((new_h_px as isize) << 16) | (new_w_px as isize));
        unsafe {
            let _ = SendMessageW(win.hwnd(), WM_SIZE, Some(WPARAM(0)), Some(lp));
        }
        {
            let g = win.entry.borrow();
            assert!((g.width_dip - (new_w_px as f32 / scale)).abs() < 0.01);
            assert!((g.height_dip - (new_h_px as f32 / scale)).abs() < 0.01);
            assert!(g.surface.is_none(), "surface must drop when pixel dimensions change");
        }

        // Verify WM_GETMINMAXINFO enforces 420 * scale x 460 * scale
        let mut mmi = MINMAXINFO::default();
        unsafe {
            let _ = SendMessageW(
                win.hwnd(),
                WM_GETMINMAXINFO,
                Some(WPARAM(0)),
                Some(LPARAM((&raw mut mmi) as isize)),
            );
        }
        assert_eq!(mmi.ptMinTrackSize.x, (420.0 * scale).round() as i32);
        assert_eq!(mmi.ptMinTrackSize.y, (460.0 * scale).round() as i32);
    }
}
