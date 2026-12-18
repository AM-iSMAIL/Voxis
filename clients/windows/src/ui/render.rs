//! Pure Win32 + Direct2D + DirectWrite + WIC rendering engine.
//! Supports offscreen PNG rendering (`--self-test` / `--shot`), DIB blitting for
//! normal Win32 windows, and premultiplied-alpha `UpdateLayeredWindow` for 60Hz overlays.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;

macro_rules! vec2 {
    ($x:expr, $y:expr) => {{
        let mut v = D2D1_BEZIER_SEGMENT::default().point1;
        v.X = $x;
        v.Y = $y;
        v
    }};
}
use windows::Win32::Foundation::{COLORREF, GlobalFree, HANDLE, HGLOBAL, HWND, POINT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN,
    D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_LARGE, D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
    D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_CUSTOM, D2D1_DASH_STYLE_SOLID,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_QUADRATIC_BEZIER_SEGMENT,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_SWEEP_DIRECTION_CLOCKWISE,
    D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Brush,
    ID2D1Factory, ID2D1LinearGradientBrush, ID2D1PathGeometry, ID2D1RadialGradientBrush, ID2D1RenderTarget,
    ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_REGULAR, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC, SelectObject, SetDIBitsToDevice,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICBitmapFrameEncode,
    IWICImagingFactory, WICBitmapCacheOnDemand, WICBitmapEncoderNoCache, WICBitmapLockRead, WICRect,
};
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};
use windows::core::{PCWSTR, w};

use super::draw::Point2;
use super::theme::{BuddyState, Palette, Rgba, VOXIS_BORDER_STOPS, font};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontWeight {
    Regular,
    Medium,
    Semibold,
    Bold,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextAlign {
    Leading,
    Center,
    Trailing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontSpec {
    pub mono: bool,
    pub size: u32, // size * 10 in tenths of a DIP so it's Hash/Eq
    pub weight: FontWeight,
}

impl FontSpec {
    pub const fn ui(size: f32, weight: FontWeight) -> Self {
        FontSpec {
            mono: false,
            size: (size * 10.0) as u32,
            weight,
        }
    }

    pub const fn mono(size: f32, weight: FontWeight) -> Self {
        FontSpec {
            mono: true,
            size: (size * 10.0) as u32,
            weight,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Gear,
    Mic,
    Cpu,
    Shield,
    Keyboard,
    Lock,
    Info,
    Play,
    Stop,
    Check,
    Close,
    Warning,
    Search,
    ChevronLeft,
    ChevronRight,
    ChevronDown,
    Copy,
    Insert,
    Chat,
    Triangle,
    Waveform,
    Cloud,
    Eye,
    Bug,
    Refresh,
    Send,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl FRect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        FRect { x, y, w, h }
    }

    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn inset(self, dx: f32, dy: f32) -> Self {
        FRect::new(
            self.x + dx,
            self.y + dy,
            (self.w - 2.0 * dx).max(0.0),
            (self.h - 2.0 * dy).max(0.0),
        )
    }

    fn to_d2d(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.x,
            top: self.y,
            right: self.x + self.w,
            bottom: self.y + self.h,
        }
    }
}

pub fn d2d_color(c: Rgba) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: c.a as f32 / 255.0,
    }
}

pub struct D2DEngine {
    pub d2d: ID2D1Factory,
    pub dwrite: IDWriteFactory,
    pub wic: IWICImagingFactory,
    formats: RefCell<HashMap<FontSpec, IDWriteTextFormat>>,
}

impl D2DEngine {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let d2d: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(|e| format!("d2d factory: {e}"))?;
            let dwrite: IDWriteFactory =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(|e| format!("dwrite factory: {e}"))?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("wic factory: {e}"))?;
            Ok(D2DEngine {
                d2d,
                dwrite,
                wic,
                formats: RefCell::new(HashMap::new()),
            })
        }
    }

    pub fn text_format(&self, spec: FontSpec) -> Result<IDWriteTextFormat, String> {
        if let Some(f) = self.formats.borrow().get(&spec) {
            return Ok(f.clone());
        }
        let family = if spec.mono {
            font::MONO
        } else if spec.size >= 200 {
            font::DISPLAY_FAMILY
        } else {
            font::UI
        };
        let weight: DWRITE_FONT_WEIGHT = match spec.weight {
            FontWeight::Regular => DWRITE_FONT_WEIGHT_REGULAR,
            FontWeight::Medium => DWRITE_FONT_WEIGHT_MEDIUM,
            FontWeight::Semibold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
            FontWeight::Bold => DWRITE_FONT_WEIGHT_BOLD,
        };
        let make_fmt = |name: &str| -> windows::core::Result<IDWriteTextFormat> {
            let name_w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            unsafe {
                self.dwrite.CreateTextFormat(
                    PCWSTR(name_w.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    spec.size as f32 / 10.0,
                    w!("en-us"),
                )
            }
        };
        let fmt = make_fmt(family)
            .or_else(|_| make_fmt(if spec.mono { "Consolas" } else { font::UI_FALLBACK }))
            .map_err(|e| format!("CreateTextFormat: {e}"))?;
        self.formats.borrow_mut().insert(spec, fmt.clone());
        Ok(fmt)
    }

    pub fn measure_text(&self, text: &str, spec: FontSpec, max_w: f32, wrap: bool) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, spec.size as f32 / 10.0 * 1.3);
        }
        let Ok(fmt) = self.text_format(spec) else {
            return (0.0, 0.0);
        };
        let text_w: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let _ = fmt.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            let Ok(layout) = self.dwrite.CreateTextLayout(&text_w, &fmt, max_w.max(1.0), 4000.0) else {
                return (0.0, 0.0);
            };
            let mut m = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut m).is_ok() {
                (m.widthIncludingTrailingWhitespace.ceil(), m.height.ceil())
            } else {
                (0.0, 0.0)
            }
        }
    }

    pub fn create_surface(&self, width_px: u32, height_px: u32, scale: f32) -> Result<RenderSurface, String> {
        RenderSurface::new(self, width_px.max(1), height_px.max(1), scale.max(1.0))
    }
}

pub struct DibCache {
    hdc: HDC,
    hbmp: HBITMAP,
    old_obj: windows::Win32::Graphics::Gdi::HGDIOBJ,
    bits: *mut u8,
    width: u32,
    height: u32,
}

impl Drop for DibCache {
    fn drop(&mut self) {
        unsafe {
            if !self.hdc.is_invalid() {
                let _ = SelectObject(self.hdc, self.old_obj);
                let _ = DeleteDC(self.hdc);
            }
            if !self.hbmp.is_invalid() {
                let _ = DeleteObject(self.hbmp.into());
            }
        }
    }
}

pub struct RenderSurface {
    pub width_px: u32,
    pub height_px: u32,
    pub scale: f32,
    pub wic_bitmap: IWICBitmap,
    pub rt: ID2D1RenderTarget,
    dib: Option<DibCache>,
}

impl RenderSurface {
    pub fn new(engine: &D2DEngine, width_px: u32, height_px: u32, scale: f32) -> Result<Self, String> {
        unsafe {
            let wic_bitmap = engine
                .wic
                .CreateBitmap(
                    width_px,
                    height_px,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapCacheOnDemand,
                )
                .map_err(|e| format!("wic CreateBitmap: {e}"))?;
            let dpi = 96.0 * scale;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                ..Default::default()
            };
            let rt = engine
                .d2d
                .CreateWicBitmapRenderTarget(&wic_bitmap, &props)
                .map_err(|e| format!("CreateWicBitmapRenderTarget: {e}"))?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(RenderSurface {
                width_px,
                height_px,
                scale,
                wic_bitmap,
                rt,
                dib: None,
            })
        }
    }

    pub fn width_dip(&self) -> f32 {
        self.width_px as f32 / self.scale
    }

    pub fn height_dip(&self) -> f32 {
        self.height_px as f32 / self.scale
    }

    pub fn begin_draw(&self) {
        unsafe {
            self.rt.BeginDraw();
        }
    }

    pub fn end_draw(&self) -> Result<(), String> {
        unsafe { self.rt.EndDraw(None, None).map_err(|e| format!("d2d EndDraw: {e}")) }
    }

    pub fn copy_pbgra_bytes(&self) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; (self.width_px as usize) * (self.height_px as usize) * 4];
        let rect = WICRect {
            X: 0,
            Y: 0,
            Width: self.width_px as i32,
            Height: self.height_px as i32,
        };
        unsafe {
            let lock = self
                .wic_bitmap
                .Lock(&rect, WICBitmapLockRead.0 as u32)
                .map_err(|e| format!("wic Lock: {e}"))?;
            let stride = lock.GetStride().map_err(|e| format!("wic GetStride: {e}"))?;
            let mut buf_size = 0u32;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            lock.GetDataPointer(&mut buf_size, &mut ptr)
                .map_err(|e| format!("wic GetDataPointer: {e}"))?;
            if ptr.is_null() {
                return Err("wic null pixel pointer".into());
            }
            let row_bytes = (self.width_px as usize) * 4;
            for y in 0..self.height_px as usize {
                let src = std::slice::from_raw_parts(ptr.add(y * (stride as usize)), row_bytes);
                out[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
            }
        }
        Ok(out)
    }

    pub fn encode_png(&self, engine: &D2DEngine) -> Result<Vec<u8>, String> {
        unsafe {
            let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true).map_err(|e| format!("png stream: {e}"))?;
            let encoder = engine
                .wic
                .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())
                .map_err(|e| format!("png encoder: {e}"))?;
            encoder
                .Initialize(&stream, WICBitmapEncoderNoCache)
                .map_err(|e| format!("png init: {e}"))?;
            let mut frame: Option<IWICBitmapFrameEncode> = None;
            encoder
                .CreateNewFrame(&mut frame, std::ptr::null_mut())
                .map_err(|e| format!("png frame: {e}"))?;
            let frame = frame.ok_or("png: no frame")?;
            frame.Initialize(None).map_err(|e| format!("png frame init: {e}"))?;
            frame
                .SetSize(self.width_px, self.height_px)
                .map_err(|e| format!("png size: {e}"))?;
            let mut fmt = GUID_WICPixelFormat32bppPBGRA;
            frame.SetPixelFormat(&mut fmt).map_err(|e| format!("png fmt: {e}"))?;
            frame
                .WriteSource(&self.wic_bitmap, std::ptr::null())
                .map_err(|e| format!("png write source: {e}"))?;
            frame.Commit().map_err(|e| format!("png frame commit: {e}"))?;
            encoder.Commit().map_err(|e| format!("png commit: {e}"))?;

            let mut stat = STATSTG::default();
            stream
                .Stat(&mut stat, STATFLAG_NONAME)
                .map_err(|e| format!("png stat: {e}"))?;
            let len = usize::try_from(stat.cbSize).map_err(|_| "png too large".to_string())?;
            stream
                .Seek(0, STREAM_SEEK_SET, None)
                .map_err(|e| format!("png seek: {e}"))?;
            let mut bytes = vec![0u8; len];
            let mut read = 0u32;
            stream
                .Read(bytes.as_mut_ptr().cast(), len as u32, Some(&mut read))
                .ok()
                .map_err(|e| format!("png read: {e}"))?;
            bytes.truncate(read as usize);
            Ok(bytes)
        }
    }

    pub fn save_png(&self, engine: &D2DEngine, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
        }
        let png = self.encode_png(engine)?;
        std::fs::write(path, png).map_err(|e| format!("write png {}: {e}", path.display()))
    }

    pub fn blit_to_hdc(&self, hdc_dst: HDC) {
        let Ok(bytes) = self.copy_pbgra_bytes() else {
            return;
        };
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: self.width_px as i32,
                biHeight: -(self.height_px as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            SetDIBitsToDevice(
                hdc_dst,
                0,
                0,
                self.width_px,
                self.height_px,
                0,
                0,
                0,
                self.height_px,
                bytes.as_ptr().cast(),
                &bmi,
                DIB_RGB_COLORS,
            );
        }
    }

    fn ensure_dib(&mut self) -> Result<&DibCache, String> {
        if self
            .dib
            .as_ref()
            .is_some_and(|d| d.width == self.width_px && d.height == self.height_px)
        {
            return Ok(self.dib.as_ref().unwrap());
        }
        self.dib = None;
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return Err("CreateCompatibleDC failed".into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.width_px as i32,
                    biHeight: -(self.height_px as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbmp = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| format!("CreateDIBSection: {e}"))?;
            if bits.is_null() {
                let _ = DeleteObject(hbmp.into());
                let _ = DeleteDC(hdc);
                return Err("CreateDIBSection returned null bits".into());
            }
            let old_obj = SelectObject(hdc, hbmp.into());
            self.dib = Some(DibCache {
                hdc,
                hbmp,
                old_obj,
                bits: bits.cast::<u8>(),
                width: self.width_px,
                height: self.height_px,
            });
            Ok(self.dib.as_ref().unwrap())
        }
    }

    pub fn update_layered(&mut self, hwnd: HWND, x: i32, y: i32, alpha: u8) -> Result<(), String> {
        let w = self.width_px;
        let h = self.height_px;
        let bytes = self.copy_pbgra_bytes()?;
        let dib = self.ensure_dib()?;
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dib.bits, bytes.len());
            let pt_dst = POINT { x, y };
            let sz = SIZE {
                cx: w as i32,
                cy: h as i32,
            };
            let pt_src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&pt_dst),
                Some(&sz),
                Some(dib.hdc),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .map_err(|e| format!("UpdateLayeredWindow: {e}"))
        }
    }
}

pub struct Painter<'a> {
    pub engine: &'a D2DEngine,
    pub rt: &'a ID2D1RenderTarget,
}

impl<'a> Painter<'a> {
    pub fn new(engine: &'a D2DEngine, surface: &'a RenderSurface) -> Self {
        Painter {
            engine,
            rt: &surface.rt,
        }
    }

    pub fn clear(&self, c: Rgba) {
        unsafe {
            self.rt.Clear(Some(&d2d_color(c)));
        }
    }

    pub fn brush(&self, c: Rgba) -> Result<ID2D1SolidColorBrush, String> {
        unsafe {
            self.rt
                .CreateSolidColorBrush(&d2d_color(c), None)
                .map_err(|e| format!("CreateSolidColorBrush: {e}"))
        }
    }

    pub fn linear_gradient(
        &self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stops: &[(f32, Rgba)],
    ) -> Result<ID2D1LinearGradientBrush, String> {
        let d2d_stops: Vec<D2D1_GRADIENT_STOP> = stops
            .iter()
            .map(|&(pos, col)| D2D1_GRADIENT_STOP {
                position: pos,
                color: d2d_color(col),
            })
            .collect();
        unsafe {
            let collection = self
                .rt
                .CreateGradientStopCollection(&d2d_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                .map_err(|e| format!("CreateGradientStopCollection: {e}"))?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: vec2!(x0, y0),
                endPoint: vec2!(x1, y1),
            };
            self.rt
                .CreateLinearGradientBrush(&props, None, &collection)
                .map_err(|e| format!("CreateLinearGradientBrush: {e}"))
        }
    }

    pub fn stroke_style(&self, round_cap: bool, dashes: Option<&[f32]>) -> Result<ID2D1StrokeStyle, String> {
        let cap = if round_cap {
            D2D1_CAP_STYLE_ROUND
        } else {
            Default::default()
        };
        let props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: cap,
            endCap: cap,
            dashCap: cap,
            lineJoin: if round_cap {
                windows::Win32::Graphics::Direct2D::D2D1_LINE_JOIN_ROUND
            } else {
                Default::default()
            },
            miterLimit: 4.0,
            dashStyle: if dashes.is_some() {
                D2D1_DASH_STYLE_CUSTOM
            } else {
                D2D1_DASH_STYLE_SOLID
            },
            dashOffset: 0.0,
        };
        unsafe {
            self.engine
                .d2d
                .CreateStrokeStyle(&props, dashes)
                .map_err(|e| format!("CreateStrokeStyle: {e}"))
        }
    }

    pub fn fill_rect(&self, r: FRect, c: Rgba) {
        if let Ok(b) = self.brush(c) {
            unsafe {
                self.rt.FillRectangle(&r.to_d2d(), &b);
            }
        }
    }

    pub fn fill_rounded_rect(&self, r: FRect, rad: f32, c: Rgba) {
        if let Ok(b) = self.brush(c) {
            let rr = D2D1_ROUNDED_RECT {
                rect: r.to_d2d(),
                radiusX: rad,
                radiusY: rad,
            };
            unsafe {
                self.rt.FillRoundedRectangle(&rr, &b);
            }
        }
    }

    pub fn fill_gradient_rect(&self, r: FRect, rad: f32, stops: &[(f32, Rgba)], vertical: bool) {
        let (x1, y1) = if vertical {
            (r.x, r.y + r.h)
        } else {
            (r.x + r.w, r.y + r.h)
        };
        if let Ok(b) = self.linear_gradient(r.x, r.y, x1, y1, stops) {
            let brush: ID2D1Brush = b.into();
            unsafe {
                if rad > 0.0 {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: r.to_d2d(),
                        radiusX: rad,
                        radiusY: rad,
                    };
                    self.rt.FillRoundedRectangle(&rr, &brush);
                } else {
                    self.rt.FillRectangle(&r.to_d2d(), &brush);
                }
            }
        }
    }

    pub fn stroke_rounded_rect(&self, r: FRect, rad: f32, c: Rgba, width: f32) {
        if let Ok(b) = self.brush(c) {
            let rr = D2D1_ROUNDED_RECT {
                rect: r.to_d2d(),
                radiusX: rad,
                radiusY: rad,
            };
            unsafe {
                self.rt.DrawRoundedRectangle(&rr, &b, width, None);
            }
        }
    }

    pub fn radial_gradient(
        &self,
        cx: f32,
        cy: f32,
        rx: f32,
        ry: f32,
        stops: &[(f32, Rgba)],
    ) -> Result<ID2D1RadialGradientBrush, String> {
        let d2d_stops: Vec<D2D1_GRADIENT_STOP> = stops
            .iter()
            .map(|&(pos, col)| D2D1_GRADIENT_STOP {
                position: pos,
                color: d2d_color(col),
            })
            .collect();
        unsafe {
            let collection = self
                .rt
                .CreateGradientStopCollection(&d2d_stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
                .map_err(|e| format!("CreateGradientStopCollection: {e}"))?;
            let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                center: vec2!(cx, cy),
                gradientOriginOffset: vec2!(0.0, 0.0),
                radiusX: rx.max(1.0),
                radiusY: ry.max(1.0),
            };
            self.rt
                .CreateRadialGradientBrush(&props, None, &collection)
                .map_err(|e| format!("CreateRadialGradientBrush: {e}"))
        }
    }

    pub fn fill_radial_glow(&self, cx: f32, cy: f32, rx: f32, ry: f32, inner: Rgba, mid: Rgba) {
        let stops = [
            (0.0, inner),
            (0.42, mid),
            (1.0, inner.with_alpha(0.0)),
        ];
        if let Ok(b) = self.radial_gradient(cx, cy, rx, ry, &stops) {
            let brush: ID2D1Brush = b.into();
            let el = D2D1_ELLIPSE {
                point: vec2!(cx, cy),
                radiusX: rx,
                radiusY: ry,
            };
            unsafe {
                self.rt.FillEllipse(&el, &brush);
            }
        }
    }

    pub fn stroke_gradient_rounded_rect(&self, r: FRect, rad: f32, stops: &[(f32, Rgba)], width: f32, diagonal: bool) {
        let (x1, y1) = if diagonal {
            (r.x + r.w, r.y + r.h)
        } else {
            (r.x + r.w, r.y)
        };
        if let Ok(b) = self.linear_gradient(r.x, r.y, x1, y1, stops) {
            let brush: ID2D1Brush = b.into();
            let rr = D2D1_ROUNDED_RECT {
                rect: r.to_d2d(),
                radiusX: rad,
                radiusY: rad,
            };
            unsafe {
                self.rt.DrawRoundedRectangle(&rr, &brush, width, None);
            }
        }
    }

    pub fn stroke_voxis_border(&self, r: FRect, rad: f32, pal: &Palette, width: f32, alpha: f32, diagonal: bool) {
        if pal.high_contrast {
            self.stroke_rounded_rect(r, rad, pal.hairline_strong, width.max(1.25));
            return;
        }
        let stops = [
            (VOXIS_BORDER_STOPS[0].0, VOXIS_BORDER_STOPS[0].1.with_alpha(alpha)),
            (VOXIS_BORDER_STOPS[1].0, VOXIS_BORDER_STOPS[1].1.with_alpha(alpha * 0.85)),
            (VOXIS_BORDER_STOPS[2].0, VOXIS_BORDER_STOPS[2].1.with_alpha(alpha)),
        ];
        self.stroke_gradient_rounded_rect(r, rad, &stops, width, diagonal);
    }

    pub fn draw_card_sheen(&self, r: FRect, rad: f32) {
        let stops = [
            (0.0, Rgba::hex_alpha(0xFFFFFF, 0.0)),
            (0.32, Rgba::hex_alpha(0xFFFFFF, 0.045)),
            (0.55, Rgba::hex_alpha(0xFFFFFF, 0.015)),
            (1.0, Rgba::hex_alpha(0xFFFFFF, 0.0)),
        ];
        if let Ok(b) = self.linear_gradient(r.x, r.y, r.x + r.w * 0.72, r.y + r.h * 1.15, &stops) {
            let brush: ID2D1Brush = b.into();
            let rr = D2D1_ROUNDED_RECT {
                rect: r.to_d2d(),
                radiusX: rad,
                radiusY: rad,
            };
            unsafe {
                self.rt.FillRoundedRectangle(&rr, &brush);
            }
        }
    }

    pub fn fill_gradient_rect_stops(&self, r: FRect, rad: f32, stops: &[(f32, Rgba)], x1: f32, y1: f32) {
        if let Ok(b) = self.linear_gradient(r.x, r.y, x1, y1, stops) {
            let brush: ID2D1Brush = b.into();
            let rr = D2D1_ROUNDED_RECT {
                rect: r.to_d2d(),
                radiusX: rad,
                radiusY: rad,
            };
            unsafe {
                self.rt.FillRoundedRectangle(&rr, &brush);
            }
        }
    }

    pub fn stroke_rounded_rect_dashed(&self, r: FRect, rad: f32, c: Rgba, width: f32, dashes: &[f32]) {
        if let (Ok(b), Ok(st)) = (self.brush(c), self.stroke_style(true, Some(dashes))) {
            let rr = D2D1_ROUNDED_RECT {
                rect: r.to_d2d(),
                radiusX: rad,
                radiusY: rad,
            };
            unsafe {
                self.rt.DrawRoundedRectangle(&rr, &b, width, Some(&st));
            }
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, radius: f32, c: Rgba) {
        self.fill_ellipse(cx, cy, radius, radius, c);
    }

    pub fn fill_ellipse(&self, cx: f32, cy: f32, rx: f32, ry: f32, c: Rgba) {
        if let Ok(b) = self.brush(c) {
            let el = D2D1_ELLIPSE {
                point: vec2!(cx, cy),
                radiusX: rx,
                radiusY: ry,
            };
            unsafe {
                self.rt.FillEllipse(&el, &b);
            }
        }
    }

    pub fn stroke_circle(&self, cx: f32, cy: f32, radius: f32, c: Rgba, width: f32) {
        self.stroke_ellipse(cx, cy, radius, radius, c, width);
    }

    pub fn stroke_ellipse(&self, cx: f32, cy: f32, rx: f32, ry: f32, c: Rgba, width: f32) {
        if let Ok(b) = self.brush(c) {
            let el = D2D1_ELLIPSE {
                point: vec2!(cx, cy),
                radiusX: rx,
                radiusY: ry,
            };
            unsafe {
                self.rt.DrawEllipse(&el, &b, width, None);
            }
        }
    }

    pub fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, c: Rgba, width: f32, round_cap: bool) {
        if let Ok(b) = self.brush(c) {
            let st = if round_cap {
                self.stroke_style(true, None).ok()
            } else {
                None
            };
            unsafe {
                self.rt.DrawLine(vec2!(x1, y1), vec2!(x2, y2), &b, width, st.as_ref());
            }
        }
    }

    pub fn draw_dashed_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, c: Rgba, width: f32, dashes: &[f32]) {
        if let (Ok(b), Ok(st)) = (self.brush(c), self.stroke_style(true, Some(dashes))) {
            unsafe {
                self.rt.DrawLine(vec2!(x1, y1), vec2!(x2, y2), &b, width, Some(&st));
            }
        }
    }

    pub fn draw_polyline(&self, pts: &[Point2], c: Rgba, width: f32) {
        if pts.len() < 2 {
            return;
        }
        let Ok(geo) = (unsafe { self.engine.d2d.CreatePathGeometry() }) else {
            return;
        };
        let Ok(sink) = (unsafe { geo.Open() }) else {
            return;
        };
        unsafe {
            sink.BeginFigure(vec2!(pts[0].x as f32, pts[0].y as f32), D2D1_FIGURE_BEGIN_HOLLOW);
            for p in &pts[1..] {
                sink.AddLine(vec2!(p.x as f32, p.y as f32));
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();
            if let (Ok(b), Ok(st)) = (self.brush(c), self.stroke_style(true, None)) {
                self.rt.DrawGeometry(&geo, &b, width, Some(&st));
            }
        }
    }

    pub fn draw_smooth_curve(&self, pts: &[Point2], c: Rgba, width: f32) {
        if pts.len() < 2 {
            return;
        }
        let segs = super::draw::smooth_segments(pts);
        let Ok(geo) = (unsafe { self.engine.d2d.CreatePathGeometry() }) else {
            return;
        };
        let Ok(sink) = (unsafe { geo.Open() }) else {
            return;
        };
        unsafe {
            sink.BeginFigure(vec2!(pts[0].x as f32, pts[0].y as f32), D2D1_FIGURE_BEGIN_HOLLOW);
            for s in segs {
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: vec2!(s.c1.x as f32, s.c1.y as f32),
                    point2: vec2!(s.c2.x as f32, s.c2.y as f32),
                    point3: vec2!(s.end.x as f32, s.end.y as f32),
                });
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();
            if let (Ok(b), Ok(st)) = (self.brush(c), self.stroke_style(true, None)) {
                self.rt.DrawGeometry(&geo, &b, width, Some(&st));
            }
        }
    }

    pub fn draw_quad_curve(&self, a: Point2, ctrl: Point2, b: Point2, c: Rgba, width: f32) {
        let Ok(geo) = (unsafe { self.engine.d2d.CreatePathGeometry() }) else {
            return;
        };
        let Ok(sink) = (unsafe { geo.Open() }) else {
            return;
        };
        unsafe {
            sink.BeginFigure(vec2!(a.x as f32, a.y as f32), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                point1: vec2!(ctrl.x as f32, ctrl.y as f32),
                point2: vec2!(b.x as f32, b.y as f32),
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();
            if let (Ok(br), Ok(st)) = (self.brush(c), self.stroke_style(true, None)) {
                self.rt.DrawGeometry(&geo, &br, width, Some(&st));
            }
        }
    }

    pub fn fill_triangle(&self, p0: Point2, p1: Point2, p2: Point2, fill: Rgba, stroke: Option<(Rgba, f32)>) {
        let Ok(geo) = (unsafe { self.engine.d2d.CreatePathGeometry() }) else {
            return;
        };
        let Ok(sink) = (unsafe { geo.Open() }) else {
            return;
        };
        unsafe {
            sink.BeginFigure(vec2!(p0.x as f32, p0.y as f32), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(vec2!(p1.x as f32, p1.y as f32));
            sink.AddLine(vec2!(p2.x as f32, p2.y as f32));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
            if let Ok(fb) = self.brush(fill) {
                self.rt.FillGeometry(&geo, &fb, None);
            }
            if let Some((sc, sw)) = stroke
                && let (Ok(sb), Ok(st)) = (self.brush(sc), self.stroke_style(true, None))
            {
                self.rt.DrawGeometry(&geo, &sb, sw, Some(&st));
            }
        }
    }

    pub fn draw_arc(&self, cx: f32, cy: f32, r: f32, start_deg: f32, sweep_deg: f32, c: Rgba, width: f32) {
        if sweep_deg.abs() < 0.5 {
            return;
        }
        if sweep_deg.abs() >= 359.5 {
            self.stroke_circle(cx, cy, r, c, width);
            return;
        }
        let Ok(geo) = (unsafe { self.engine.d2d.CreatePathGeometry() }) else {
            return;
        };
        let Ok(sink) = (unsafe { geo.Open() }) else {
            return;
        };
        let a0 = start_deg.to_radians();
        let a1 = (start_deg + sweep_deg).to_radians();
        let sx = cx + r * a0.cos();
        let sy = cy + r * a0.sin();
        let ex = cx + r * a1.cos();
        let ey = cy + r * a1.sin();
        let large = if sweep_deg.abs() > 180.0 {
            D2D1_ARC_SIZE_LARGE
        } else {
            D2D1_ARC_SIZE_SMALL
        };
        let dir = if sweep_deg >= 0.0 {
            D2D1_SWEEP_DIRECTION_CLOCKWISE
        } else {
            D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
        };
        unsafe {
            sink.BeginFigure(vec2!(sx, sy), D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: vec2!(ex, ey),
                size: D2D_SIZE_F { width: r, height: r },
                rotationAngle: 0.0,
                sweepDirection: dir,
                arcSize: large,
            });
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            let _ = sink.Close();
            if let (Ok(b), Ok(st)) = (self.brush(c), self.stroke_style(true, None)) {
                self.rt.DrawGeometry(&geo, &b, width, Some(&st));
            }
        }
    }

    pub fn draw_text(
        &self,
        text: &str,
        rect: FRect,
        spec: FontSpec,
        color: Rgba,
        align: TextAlign,
        vcenter: bool,
        wrap: bool,
    ) {
        if text.is_empty() || rect.w <= 0.5 || rect.h <= 0.5 {
            return;
        }
        let Ok(fmt) = self.engine.text_format(spec) else {
            return;
        };
        let Ok(brush) = self.brush(color) else {
            return;
        };
        let text_w: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let _ = fmt.SetTextAlignment(match align {
                TextAlign::Leading => DWRITE_TEXT_ALIGNMENT_LEADING,
                TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                TextAlign::Trailing => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            let _ = fmt.SetParagraphAlignment(if vcenter {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            });
            let _ = fmt.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            if let Ok(layout) = self.engine.dwrite.CreateTextLayout(&text_w, &fmt, rect.w, rect.h) {
                self.rt
                    .DrawTextLayout(vec2!(rect.x, rect.y), &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
            }
        }
    }

    pub fn draw_text_exact(&self, text: &str, x: f32, y: f32, max_w: f32, spec: FontSpec, color: Rgba) {
        self.draw_text(
            text,
            FRect::new(x, y, max_w, 2000.0),
            spec,
            color,
            TextAlign::Leading,
            false,
            true,
        );
    }

    pub fn drop_geometry(&self, x: f32, y: f32, size: f32) -> Option<ID2D1PathGeometry> {
        let k = size / 28.0;
        let pt = |px: f32, py: f32| vec2!(x + px * k, y + py * k);
        let geo = unsafe { self.engine.d2d.CreatePathGeometry().ok()? };
        let sink = unsafe { geo.Open().ok()? };
        unsafe {
            sink.BeginFigure(pt(3.0, 3.0), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(pt(18.43, 7.34));
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: pt(7.34, 18.43),
                size: D2D_SIZE_F {
                    width: 9.0 * k,
                    height: 9.0 * k,
                },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_LARGE,
            });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
        }
        Some(geo)
    }

    pub fn draw_drop_mark(&self, x: f32, y: f32, size: f32, state: BuddyState, palette: &Palette, stroke_alpha: f32) {
        const VOXIS_ICON_BGRA: &[u8] = include_bytes!("../../assets/voxis-icon-128.bgra");
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let drew_logo = unsafe {
            self.rt
                .CreateBitmap(
                    D2D_SIZE_U { width: 128, height: 128 },
                    Some(VOXIS_ICON_BGRA.as_ptr().cast()),
                    128 * 4,
                    &props,
                )
                .map(|bmp| {
                    let dst = D2D_RECT_F {
                        left: x,
                        top: y,
                        right: x + size,
                        bottom: y + size,
                    };
                    self.rt.DrawBitmap(
                        &bmp,
                        Some(&dst),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                })
                .is_ok()
        };
        if !drew_logo {
            let Some(geo) = self.drop_geometry(x, y, size) else {
                return;
            };
            let cols = state.body_colors(palette);
            let stops = [(0.0, cols[0]), (0.5, cols[1]), (1.0, cols[2])];
            if let Ok(grad) = self.linear_gradient(x, y, x + size, y + size, &stops) {
                let b: ID2D1Brush = grad.into();
                unsafe {
                    self.rt.FillGeometry(&geo, &b, None);
                }
            }
            if stroke_alpha > 0.0
                && let Ok(sb) = self.brush(Rgba::hex_alpha(0xFFFFFF, stroke_alpha))
            {
                unsafe {
                    self.rt.DrawGeometry(&geo, &sb, 1.5 * (size / 28.0).max(0.7), None);
                }
            }
        }
        // Subtle corner status badge only on larger hero/buddy marks so small 24px icons stay unobstructed.
        if size >= 36.0 {
            let badge_r = (size * 0.20).clamp(6.0, 9.0);
            let bx = x + size - badge_r * 0.7;
            let by = y + size - badge_r * 0.7;
            let white = Rgba::hex(0xFFFFFF);
            match state {
                BuddyState::Paused | BuddyState::Waiting => {
                    self.fill_circle(bx, by, badge_r, palette.accent);
                    let bw = badge_r * 0.34;
                    let bh = badge_r * 0.95;
                    self.fill_rounded_rect(FRect::new(bx - bw * 1.25, by - bh * 0.5, bw, bh), 0.6, white);
                    self.fill_rounded_rect(FRect::new(bx + bw * 0.25, by - bh * 0.5, bw, bh), 0.6, white);
                }
                BuddyState::Error => {
                    self.fill_circle(bx, by, badge_r, palette.danger);
                    self.draw_text(
                        "!",
                        FRect::new(bx - badge_r, by - badge_r, badge_r * 2.0, badge_r * 2.0),
                        FontSpec::ui(badge_r * 1.35, FontWeight::Semibold),
                        white,
                        TextAlign::Center,
                        true,
                        false,
                    );
                }
                BuddyState::Done => {
                    self.fill_circle(bx, by, badge_r, palette.live);
                    self.draw_icon(
                        IconKind::Check,
                        FRect::new(bx - badge_r * 0.65, by - badge_r * 0.65, badge_r * 1.3, badge_r * 1.3),
                        white,
                    );
                }
                _ => {}
            }
        }
    }

    /// Vector icon renderer (NO emojis anywhere in UI).
    pub fn draw_icon(&self, kind: IconKind, r: FRect, c: Rgba) {
        let cx = r.x + r.w * 0.5;
        let cy = r.y + r.h * 0.5;
        let s = r.w.min(r.h);
        let lw = (s * 0.13).clamp(1.2, 2.4);
        match kind {
            IconKind::Check => {
                let pts = [
                    Point2::new((r.x + r.w * 0.18) as f64, (r.y + r.h * 0.52) as f64),
                    Point2::new((r.x + r.w * 0.42) as f64, (r.y + r.h * 0.76) as f64),
                    Point2::new((r.x + r.w * 0.84) as f64, (r.y + r.h * 0.24) as f64),
                ];
                self.draw_polyline(&pts, c, lw * 1.15);
            }
            IconKind::Close => {
                let p = s * 0.26;
                self.draw_line(cx - p, cy - p, cx + p, cy + p, c, lw, true);
                self.draw_line(cx + p, cy - p, cx - p, cy + p, c, lw, true);
            }
            IconKind::ChevronLeft => {
                let pts = [
                    Point2::new((cx + s * 0.14) as f64, (cy - s * 0.28) as f64),
                    Point2::new((cx - s * 0.16) as f64, cy as f64),
                    Point2::new((cx + s * 0.14) as f64, (cy + s * 0.28) as f64),
                ];
                self.draw_polyline(&pts, c, lw);
            }
            IconKind::ChevronRight => {
                let pts = [
                    Point2::new((cx - s * 0.14) as f64, (cy - s * 0.28) as f64),
                    Point2::new((cx + s * 0.16) as f64, cy as f64),
                    Point2::new((cx - s * 0.14) as f64, (cy + s * 0.28) as f64),
                ];
                self.draw_polyline(&pts, c, lw);
            }
            IconKind::ChevronDown => {
                let pts = [
                    Point2::new((cx - s * 0.28) as f64, (cy - s * 0.12) as f64),
                    Point2::new(cx as f64, (cy + s * 0.16) as f64),
                    Point2::new((cx + s * 0.28) as f64, (cy - s * 0.12) as f64),
                ];
                self.draw_polyline(&pts, c, lw);
            }
            IconKind::Play => {
                self.fill_triangle(
                    Point2::new((cx - s * 0.24) as f64, (cy - s * 0.30) as f64),
                    Point2::new((cx + s * 0.30) as f64, cy as f64),
                    Point2::new((cx - s * 0.24) as f64, (cy + s * 0.30) as f64),
                    c,
                    None,
                );
            }
            IconKind::Stop => {
                let b = s * 0.54;
                self.fill_rounded_rect(FRect::new(cx - b * 0.5, cy - b * 0.5, b, b), s * 0.12, c);
            }
            IconKind::Mic => {
                self.stroke_rounded_rect(
                    FRect::new(cx - s * 0.16, cy - s * 0.38, s * 0.32, s * 0.48),
                    s * 0.16,
                    c,
                    lw,
                );
                self.draw_arc(cx, cy - s * 0.04, s * 0.28, 0.0, 180.0, c, lw);
                self.draw_line(cx, cy + s * 0.24, cx, cy + s * 0.40, c, lw, true);
                self.draw_line(cx - s * 0.16, cy + s * 0.40, cx + s * 0.16, cy + s * 0.40, c, lw, true);
            }
            IconKind::Gear => {
                self.stroke_circle(cx, cy, s * 0.24, c, lw);
                self.stroke_circle(cx, cy, s * 0.10, c, lw * 0.8);
                for i in 0..8 {
                    let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                    self.draw_line(
                        cx + ang.cos() * s * 0.26,
                        cy + ang.sin() * s * 0.26,
                        cx + ang.cos() * s * 0.38,
                        cy + ang.sin() * s * 0.38,
                        c,
                        lw * 1.1,
                        true,
                    );
                }
            }
            IconKind::Cpu => {
                let box_r = FRect::new(cx - s * 0.24, cy - s * 0.24, s * 0.48, s * 0.48);
                self.stroke_rounded_rect(box_r, s * 0.08, c, lw);
                self.fill_rounded_rect(box_r.inset(s * 0.12, s * 0.12), s * 0.04, c);
                for o in [-s * 0.12, s * 0.12] {
                    self.draw_line(cx + o, cy - s * 0.38, cx + o, cy - s * 0.24, c, lw * 0.85, true);
                    self.draw_line(cx + o, cy + s * 0.24, cx + o, cy + s * 0.38, c, lw * 0.85, true);
                    self.draw_line(cx - s * 0.38, cy + o, cx - s * 0.24, cy + o, c, lw * 0.85, true);
                    self.draw_line(cx + s * 0.24, cy + o, cx + s * 0.38, cy + o, c, lw * 0.85, true);
                }
            }
            IconKind::Shield => {
                let pts = [
                    Point2::new(cx as f64, (cy - s * 0.36) as f64),
                    Point2::new((cx + s * 0.30) as f64, (cy - s * 0.22) as f64),
                    Point2::new((cx + s * 0.26) as f64, (cy + s * 0.12) as f64),
                    Point2::new(cx as f64, (cy + s * 0.36) as f64),
                    Point2::new((cx - s * 0.26) as f64, (cy + s * 0.12) as f64),
                    Point2::new((cx - s * 0.30) as f64, (cy - s * 0.22) as f64),
                    Point2::new(cx as f64, (cy - s * 0.36) as f64),
                ];
                self.draw_polyline(&pts, c, lw);
            }
            IconKind::Keyboard => {
                let kb = FRect::new(cx - s * 0.38, cy - s * 0.24, s * 0.76, s * 0.48);
                self.stroke_rounded_rect(kb, s * 0.08, c, lw);
                for dx in [-s * 0.22, 0.0, s * 0.22] {
                    self.fill_circle(cx + dx, cy - s * 0.06, s * 0.045, c);
                }
                self.draw_line(cx - s * 0.18, cy + s * 0.10, cx + s * 0.18, cy + s * 0.10, c, lw, true);
            }
            IconKind::Lock => {
                self.stroke_rounded_rect(
                    FRect::new(cx - s * 0.26, cy - s * 0.06, s * 0.52, s * 0.38),
                    s * 0.08,
                    c,
                    lw,
                );
                self.draw_arc(cx, cy - s * 0.06, s * 0.17, 180.0, 180.0, c, lw);
            }
            IconKind::Info => {
                self.stroke_circle(cx, cy, s * 0.36, c, lw);
                self.fill_circle(cx, cy - s * 0.15, s * 0.055, c);
                self.draw_line(cx, cy - s * 0.02, cx, cy + s * 0.20, c, lw, true);
            }
            IconKind::Warning => {
                self.fill_triangle(
                    Point2::new(cx as f64, (cy - s * 0.34) as f64),
                    Point2::new((cx + s * 0.34) as f64, (cy + s * 0.28) as f64),
                    Point2::new((cx - s * 0.34) as f64, (cy + s * 0.28) as f64),
                    c.with_alpha(0.18),
                    Some((c, lw)),
                );
                self.draw_line(cx, cy - s * 0.10, cx, cy + s * 0.07, c, lw, true);
                self.fill_circle(cx, cy + s * 0.18, s * 0.045, c);
            }
            IconKind::Search => {
                self.stroke_circle(cx - s * 0.06, cy - s * 0.06, s * 0.24, c, lw);
                self.draw_line(cx + s * 0.12, cy + s * 0.12, cx + s * 0.34, cy + s * 0.34, c, lw, true);
            }
            IconKind::Copy => {
                self.stroke_rounded_rect(
                    FRect::new(cx - s * 0.26, cy - s * 0.12, s * 0.42, s * 0.46),
                    s * 0.06,
                    c,
                    lw,
                );
                self.stroke_rounded_rect(
                    FRect::new(cx - s * 0.12, cy - s * 0.30, s * 0.42, s * 0.46),
                    s * 0.06,
                    c,
                    lw,
                );
            }
            IconKind::Insert => {
                self.draw_line(cx - s * 0.30, cy, cx + s * 0.24, cy, c, lw, true);
                let pts = [
                    Point2::new((cx + s * 0.08) as f64, (cy - s * 0.18) as f64),
                    Point2::new((cx + s * 0.28) as f64, cy as f64),
                    Point2::new((cx + s * 0.08) as f64, (cy + s * 0.18) as f64),
                ];
                self.draw_polyline(&pts, c, lw);
            }
            IconKind::Chat => {
                self.stroke_rounded_rect(
                    FRect::new(cx - s * 0.34, cy - s * 0.26, s * 0.68, s * 0.44),
                    s * 0.12,
                    c,
                    lw,
                );
                self.draw_line(cx - s * 0.16, cy + s * 0.18, cx - s * 0.22, cy + s * 0.34, c, lw, true);
            }
            IconKind::Triangle => {
                self.fill_triangle(
                    Point2::new(cx as f64, (cy - s * 0.30) as f64),
                    Point2::new((cx + s * 0.30) as f64, (cy + s * 0.24) as f64),
                    Point2::new((cx - s * 0.30) as f64, (cy + s * 0.24) as f64),
                    c,
                    None,
                );
            }
            IconKind::Waveform => {
                for (dx, h) in [(-0.28, 0.26), (-0.10, 0.56), (0.08, 0.72), (0.26, 0.38)] {
                    self.draw_line(
                        cx + s * dx,
                        cy - s * h * 0.5,
                        cx + s * dx,
                        cy + s * h * 0.5,
                        c,
                        lw,
                        true,
                    );
                }
            }
            IconKind::Cloud => {
                self.stroke_rounded_rect(
                    FRect::new(cx - s * 0.34, cy - s * 0.04, s * 0.68, s * 0.30),
                    s * 0.14,
                    c,
                    lw,
                );
                self.draw_arc(cx - s * 0.04, cy - s * 0.06, s * 0.18, 180.0, 180.0, c, lw);
            }
            IconKind::Eye => {
                self.draw_arc(cx, cy + s * 0.18, s * 0.36, 220.0, 100.0, c, lw);
                self.draw_arc(cx, cy - s * 0.18, s * 0.36, 40.0, 100.0, c, lw);
                self.fill_circle(cx, cy, s * 0.12, c);
            }
            IconKind::Bug => {
                self.stroke_rounded_rect(
                    FRect::new(cx - s * 0.20, cy - s * 0.18, s * 0.40, s * 0.46),
                    s * 0.16,
                    c,
                    lw,
                );
                self.draw_line(cx - s * 0.34, cy, cx + s * 0.34, cy, c, lw * 0.9, true);
                self.draw_line(
                    cx - s * 0.32,
                    cy + s * 0.18,
                    cx + s * 0.32,
                    cy + s * 0.18,
                    c,
                    lw * 0.9,
                    true,
                );
            }
            IconKind::Refresh => {
                self.draw_arc(cx, cy, s * 0.28, 30.0, 290.0, c, lw);
            }
            IconKind::Send => {
                let pts = [
                    Point2::new((r.x + r.w * 0.14) as f64, (r.y + r.h * 0.44) as f64),
                    Point2::new((r.x + r.w * 0.88) as f64, (r.y + r.h * 0.14) as f64),
                    Point2::new((r.x + r.w * 0.56) as f64, (r.y + r.h * 0.88) as f64),
                    Point2::new((r.x + r.w * 0.42) as f64, (r.y + r.h * 0.56) as f64),
                    Point2::new((r.x + r.w * 0.14) as f64, (r.y + r.h * 0.44) as f64),
                ];
                self.draw_polyline(&pts, c, lw * 0.9);
                self.draw_line(
                    r.x + r.w * 0.42,
                    r.y + r.h * 0.56,
                    r.x + r.w * 0.84,
                    r.y + r.h * 0.18,
                    c,
                    lw * 0.8,
                    true,
                );
            }
        }
    }
}

/// Interactive hit rectangle returned by layout/paint passes.
#[derive(Debug, Clone)]
pub struct HitRegion {
    pub id: &'static str,
    pub arg: String,
    pub rect: FRect,
}

#[derive(Debug, Clone, Default)]
pub struct HitMap {
    pub regions: Vec<HitRegion>,
}

impl HitMap {
    pub fn clear(&mut self) {
        self.regions.clear();
    }

    pub fn push(&mut self, id: &'static str, arg: impl Into<String>, rect: FRect) {
        self.regions.push(HitRegion {
            id,
            arg: arg.into(),
            rect,
        });
    }

    pub fn hit_test(&self, x: f32, y: f32) -> Option<(&'static str, &str)> {
        self.regions
            .iter()
            .rev()
            .find(|r| r.rect.contains(x, y))
            .map(|r| (r.id, r.arg.as_str()))
    }
}

#[derive(Debug, Clone, Default)]
pub struct TextFieldState {
    pub text: String,
    pub cursor_char: usize,
    pub focused: bool,
    pub password: bool,
}

impl TextFieldState {
    pub fn set_text(&mut self, s: impl Into<String>) {
        self.text = s.into();
        self.cursor_char = self.text.chars().count();
    }

    pub fn display_text(&self) -> String {
        if self.password {
            "•".repeat(self.text.chars().count())
        } else {
            self.text.clone()
        }
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        let byte_idx = self.byte_index_at(self.cursor_char);
        self.text.insert(byte_idx, ch);
        self.cursor_char += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        for ch in s.chars() {
            if !ch.is_control() || ch == '\n' {
                let byte_idx = self.byte_index_at(self.cursor_char);
                self.text.insert(byte_idx, ch);
                self.cursor_char += 1;
            }
        }
    }

    pub fn backspace(&mut self) {
        if self.cursor_char == 0 {
            return;
        }
        let start = self.byte_index_at(self.cursor_char - 1);
        let end = self.byte_index_at(self.cursor_char);
        self.text.replace_range(start..end, "");
        self.cursor_char -= 1;
    }

    pub fn delete_forward(&mut self) {
        let len = self.text.chars().count();
        if self.cursor_char >= len {
            return;
        }
        let start = self.byte_index_at(self.cursor_char);
        let end = self.byte_index_at(self.cursor_char + 1);
        self.text.replace_range(start..end, "");
    }

    pub fn move_left(&mut self) {
        self.cursor_char = self.cursor_char.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let len = self.text.chars().count();
        if self.cursor_char < len {
            self.cursor_char += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor_char = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor_char = self.text.chars().count();
    }

    fn byte_index_at(&self, char_pos: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_pos)
            .map(|(idx, _)| idx)
            .unwrap_or(self.text.len())
    }

    pub fn paint(
        &self,
        p: &Painter<'_>,
        rect: FRect,
        placeholder: &str,
        mono: bool,
        pal: &Palette,
        caret_visible: bool,
    ) {
        p.fill_rounded_rect(rect, super::theme::radius::FIELD, pal.surface);
        p.stroke_rounded_rect(
            rect,
            super::theme::radius::FIELD,
            if self.focused { pal.accent } else { pal.hairline_strong },
            if self.focused { 1.5 } else { 1.0 },
        );
        let spec = if mono {
            FontSpec::mono(font::BODY, FontWeight::Regular)
        } else {
            FontSpec::ui(font::BODY, FontWeight::Regular)
        };
        let shown = self.display_text();
        let text_rect = rect.inset(10.0, 6.0);
        if shown.is_empty() {
            p.draw_text(
                placeholder,
                text_rect,
                spec,
                pal.ink_subtle,
                TextAlign::Leading,
                true,
                false,
            );
        } else {
            p.draw_text(&shown, text_rect, spec, pal.ink, TextAlign::Leading, true, false);
        }
        if self.focused && caret_visible {
            let before: String = shown.chars().take(self.cursor_char).collect();
            let (tw, _) = p.engine.measure_text(&before, spec, 2000.0, false);
            let cx = (text_rect.x + tw).min(text_rect.x + text_rect.w - 2.0);
            p.draw_line(
                cx,
                text_rect.y + 3.0,
                cx,
                text_rect.y + text_rect.h - 3.0,
                pal.accent,
                1.5,
                false,
            );
        }
    }
}

pub fn clipboard_set_text(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
            let _ = CloseClipboard();
            return false;
        };
        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            let _ = CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(), ptr.cast::<u8>(), bytes);
        let _ = GlobalUnlock(hmem);
        let ok = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))).is_ok();
        if !ok {
            let _ = GlobalFree(Some(hmem));
        }
        let _ = CloseClipboard();
        ok
    }
}

pub fn clipboard_get_text() -> Option<String> {
    unsafe {
        if OpenClipboard(None).is_err() {
            return None;
        }
        let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
        let hmem = HGLOBAL(handle.0);
        let ptr = GlobalLock(hmem) as *const u16;
        if ptr.is_null() {
            let _ = CloseClipboard();
            return None;
        }
        let mut len = 0usize;
        while *ptr.add(len) != 0 && len < 65_536 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice);
        let _ = GlobalUnlock(hmem);
        let _ = CloseClipboard();
        Some(text)
    }
}
