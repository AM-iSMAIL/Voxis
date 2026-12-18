//! Voxis design tokens matching `app/Sources/VoxisClient/UI/Theme.swift`
//! and `app/Sources/VoxisApp/OnboardingStyle.swift`, adapted for Windows
//! Light, Dark, and High Contrast modes.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn hex(rgb: u32) -> Self {
        Rgba {
            r: ((rgb >> 16) & 0xFF) as u8,
            g: ((rgb >> 8) & 0xFF) as u8,
            b: (rgb & 0xFF) as u8,
            a: 255,
        }
    }

    pub const fn hex_alpha(rgb: u32, a: f32) -> Self {
        let clamped = if a < 0.0 {
            0.0
        } else if a > 1.0 {
            1.0
        } else {
            a
        };
        Rgba {
            r: ((rgb >> 16) & 0xFF) as u8,
            g: ((rgb >> 8) & 0xFF) as u8,
            b: (rgb & 0xFF) as u8,
            a: (clamped * 255.0 + 0.5) as u8,
        }
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        let clamped = if a < 0.0 {
            0.0
        } else if a > 1.0 {
            1.0
        } else {
            a
        };
        Rgba {
            r: self.r,
            g: self.g,
            b: self.b,
            a: (clamped * (self.a as f32) + 0.5) as u8,
        }
    }

    pub fn from_colorref(cr: u32) -> Self {
        Rgba {
            r: (cr & 0xFF) as u8,
            g: ((cr >> 8) & 0xFF) as u8,
            b: ((cr >> 16) & 0xFF) as u8,
            a: 255,
        }
    }

    pub fn as_f32(self) -> [f32; 4] {
        [
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a as f32 / 255.0,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
    HighContrast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub mode: ThemeMode,
    pub high_contrast: bool,
    pub canvas: Rgba,
    pub surface: Rgba,
    pub surface_raised: Rgba,
    pub card_selected: Rgba,
    pub ink: Rgba,
    pub ink_muted: Rgba,
    pub ink_subtle: Rgba,
    pub hairline: Rgba,
    pub hairline_strong: Rgba,
    pub accent: Rgba,
    pub accent_hi: Rgba,
    pub accent_deep: Rgba,
    pub accent_soft: Rgba,
    pub accent_btn: Rgba,
    pub accent_text: Rgba,
    pub sky: Rgba,
    pub live: Rgba,
    pub ok_text: Rgba,
    pub danger: Rgba,
    pub warn: Rgba,
    pub warn_deep: Rgba,
    pub sky_stops: [Rgba; 4],
}

pub const VOXIS_BORDER_CYAN: Rgba = Rgba::hex(0x22D3EE);
pub const VOXIS_BORDER_BLUE: Rgba = Rgba::hex(0x3B82F6);
pub const VOXIS_BORDER_VIOLET: Rgba = Rgba::hex(0xA855F7);
pub const VOXIS_BORDER_STOPS: [(f32, Rgba); 3] = [
    (0.0, VOXIS_BORDER_CYAN),
    (0.52, VOXIS_BORDER_BLUE),
    (1.0, VOXIS_BORDER_VIOLET),
];

impl Palette {
    pub const fn light() -> Self {
        Palette {
            mode: ThemeMode::Light,
            high_contrast: false,
            canvas: Rgba::hex(0xF2F3F5),
            surface: Rgba::hex(0xFFFFFF),
            surface_raised: Rgba::hex(0xF6F7F9),
            card_selected: Rgba::hex(0xEDF4FF),
            ink: Rgba::hex(0x15171C),
            ink_muted: Rgba::hex(0x5A606C),
            ink_subtle: Rgba::hex(0x8C919C),
            hairline: Rgba::hex_alpha(0x15171C, 0.10),
            hairline_strong: Rgba::hex_alpha(0x15171C, 0.16),
            accent: Rgba::hex(0x2563EB),
            accent_hi: Rgba::hex(0x60A5FA),
            accent_deep: Rgba::hex(0x1D4ED8),
            accent_soft: Rgba::hex_alpha(0x2563EB, 0.12),
            accent_btn: Rgba::hex(0x1D4ED8),
            accent_text: Rgba::hex(0x1E40AF),
            sky: Rgba::hex(0x5E9BFF),
            live: Rgba::hex(0x1FA971),
            ok_text: Rgba::hex(0x137A50),
            danger: Rgba::hex(0xE3365A),
            warn: Rgba::hex(0xF2A600),
            warn_deep: Rgba::hex(0xD48A00),
            sky_stops: [
                Rgba::hex(0xA9C6F2),
                Rgba::hex(0xC6DAF7),
                Rgba::hex(0xDCEBFF),
                Rgba::hex(0x9BC3FF),
            ],
        }
    }

    pub const fn dark() -> Self {
        Palette {
            mode: ThemeMode::Dark,
            high_contrast: false,
            canvas: Rgba::hex(0x020306),
            surface: Rgba::hex(0x070A0F),
            surface_raised: Rgba::hex(0x0D1118),
            card_selected: Rgba::hex(0x101A2E),
            ink: Rgba::hex(0xF5F7FA),
            ink_muted: Rgba::hex(0x9AA3B2),
            ink_subtle: Rgba::hex(0x646E7D),
            hairline: Rgba::hex_alpha(0xFFFFFF, 0.085),
            hairline_strong: Rgba::hex_alpha(0xFFFFFF, 0.16),
            accent: Rgba::hex(0x3B82F6),
            accent_hi: Rgba::hex(0x38BDF8),
            accent_deep: Rgba::hex(0x2563EB),
            accent_soft: Rgba::hex_alpha(0x38BDF8, 0.14),
            accent_btn: Rgba::hex(0x1D4ED8),
            accent_text: Rgba::hex(0x6BA9FF),
            sky: Rgba::hex(0x22D3EE),
            live: Rgba::hex(0x2FD588),
            ok_text: Rgba::hex(0xC5D0DE),
            danger: Rgba::hex(0xFF5577),
            warn: Rgba::hex(0xFFBB2E),
            warn_deep: Rgba::hex(0xE8A010),
            sky_stops: [
                Rgba::hex(0x040A14),
                Rgba::hex(0x0A1628),
                Rgba::hex(0x181331),
                Rgba::hex(0x0891B2),
            ],
        }
    }

    pub fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Light => Self::light(),
            ThemeMode::Dark => Self::dark(),
            ThemeMode::HighContrast => {
                #[cfg(windows)]
                {
                    high_contrast_palette()
                }
                #[cfg(not(windows))]
                {
                    Self::dark()
                }
            }
        }
    }

    pub fn detect() -> Self {
        #[cfg(windows)]
        {
            if is_high_contrast() {
                return high_contrast_palette();
            }
        }
        Self::dark()
    }
}

pub mod font {
    pub const UI: &str = "Segoe UI Variable Text";
    pub const DISPLAY_FAMILY: &str = "Segoe UI Variable Display";
    pub const UI_FALLBACK: &str = "Segoe UI";
    pub const MONO: &str = "Cascadia Mono";

    pub const DISPLAY: f32 = 24.0;
    pub const OB_TITLE: f32 = 28.0;
    pub const TITLE: f32 = 16.0;
    pub const BUBBLE: f32 = 13.5;
    pub const HEADLINE: f32 = 13.0;
    pub const BODY: f32 = 13.0;
    pub const LABEL: f32 = 12.0;
    pub const CALLOUT: f32 = 12.0;
    pub const CAPTION: f32 = 11.0;
    pub const MONO_SIZE: f32 = 11.0;
}

pub mod space {
    pub const S4: f32 = 4.0;
    pub const S6: f32 = 6.0;
    pub const S8: f32 = 8.0;
    pub const S12: f32 = 12.0;
    pub const S16: f32 = 16.0;
    pub const S20: f32 = 20.0;
    pub const S24: f32 = 24.0;
    pub const S32: f32 = 32.0;
    pub const POPOVER_PADDING: f32 = 14.0;
    pub const COMMAND_BOX_WIDTH: f32 = 360.0;
}

pub mod radius {
    pub const BUBBLE: f32 = 16.0;
    pub const POPOVER: f32 = 16.0;
    pub const WINDOW: f32 = 16.0;
    pub const CARD: f32 = 12.0;
    pub const FIELD: f32 = 8.0;
    pub const BUTTON: f32 = 8.0;
    pub const SEGMENT: f32 = 12.0;
    pub const KEYCAP: f32 = 6.0;
}

pub mod buddy {
    pub const SIZE: f64 = 28.0;
    pub const TIP_X: f64 = 3.0;
    pub const TIP_Y: f64 = 3.0;
    pub const TIP_TO_CENTER_X: f64 = 13.0;
    pub const TIP_TO_CENTER_Y: f64 = 13.0;
    pub const REST_OFFSET_X: f64 = 24.0;
    pub const REST_OFFSET_Y: f64 = 20.0;
    pub const BREATH_PERIOD: f64 = 3.6;
    pub const TRAIL_SAMPLES: usize = 12;
    pub const TRAIL_STEP: f64 = 0.022;
    pub const MAX_TILT: f64 = 40.0;
    pub const PILL_GAP: f64 = 22.0;
    pub const APPROVE_SETTLE_SECS: f64 = 0.5;
    pub const GUIDE_INK_SECS: f64 = 6.0;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum CursorSpeed {
        Slow,
        #[default]
        Normal,
        Fast,
    }

    impl CursorSpeed {
        pub fn parse(s: &str) -> Self {
            match s {
                "slow" => CursorSpeed::Slow,
                "fast" => CursorSpeed::Fast,
                _ => CursorSpeed::Normal,
            }
        }

        pub fn as_str(self) -> &'static str {
            match self {
                CursorSpeed::Slow => "slow",
                CursorSpeed::Normal => "normal",
                CursorSpeed::Fast => "fast",
            }
        }

        pub fn factor(self) -> f64 {
            match self {
                CursorSpeed::Slow => 0.65,
                CursorSpeed::Normal => 1.0,
                CursorSpeed::Fast => 1.6,
            }
        }
    }

    pub fn flight_duration(distance: f64, speed: CursorSpeed) -> f64 {
        (distance / 900.0).clamp(0.55, 1.2) / speed.factor()
    }

    pub fn arc_lift(distance: f64) -> f64 {
        (distance * 0.22).min(110.0)
    }
}

/// Companion overlay state (`Theme.swift` `BuddyState`, 8 states).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BuddyState {
    #[default]
    Idle, // sleeping
    Listening, // waking
    Thinking,  // looking/thinking
    Working,   // acting
    Waiting,   // confirming
    Paused,    // paused
    Error,     // cutaway/error
    Done,      // done
}

impl BuddyState {
    pub fn from_label(label: &str) -> Self {
        match label {
            "Listening" => BuddyState::Listening,
            "Thinking" => BuddyState::Thinking,
            "Working" => BuddyState::Working,
            "Paused" => BuddyState::Paused,
            "Waiting for you" => BuddyState::Waiting,
            "Done" => BuddyState::Done,
            "Error" => BuddyState::Error,
            _ => BuddyState::Idle,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            BuddyState::Idle => "",
            BuddyState::Listening => "Listening",
            BuddyState::Thinking => "Thinking",
            BuddyState::Working => "Working",
            BuddyState::Waiting => "Waiting for you",
            BuddyState::Paused => "Paused",
            BuddyState::Error => "Error",
            BuddyState::Done => "Done",
        }
    }

    pub fn dot_color(self, p: &Palette) -> Rgba {
        match self {
            BuddyState::Waiting | BuddyState::Paused => p.accent,
            BuddyState::Error => p.danger,
            BuddyState::Done => p.live,
            _ => p.accent,
        }
    }

    pub fn body_colors(self, p: &Palette) -> [Rgba; 3] {
        match self {
            BuddyState::Waiting | BuddyState::Paused => [p.accent_hi, p.accent, p.accent_deep],
            BuddyState::Error => [p.danger.with_alpha(0.85), p.danger, p.danger],
            _ => [p.accent_hi, p.accent, p.accent_deep],
        }
    }
}

#[cfg(windows)]
pub fn is_high_contrast() -> bool {
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW};
    let mut hc = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: valid HIGHCONTRASTW struct with cbSize set.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&mut hc as *mut HIGHCONTRASTW).cast()),
            Default::default(),
        )
    }
    .is_ok();
    ok && (hc.dwFlags & HCF_HIGHCONTRASTON) != Default::default()
}

#[cfg(windows)]
pub fn apps_use_light_theme() -> bool {
    reg_personalize_bool("AppsUseLightTheme").unwrap_or(true)
}

#[cfg(windows)]
pub fn system_uses_light_theme() -> bool {
    reg_personalize_bool("SystemUsesLightTheme").unwrap_or(true)
}

#[cfg(windows)]
fn reg_personalize_bool(value: &str) -> Option<bool> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::PCWSTR;
    let subkey: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let val_w: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    let mut out = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: valid buffer and size for RegGetValueW.
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut out as *mut u32).cast()),
            Some(&mut size),
        )
    }
    .is_ok();
    ok.then_some(out != 0)
}

#[cfg(windows)]
pub fn reduce_motion() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW};
    let mut animations_enabled = 1i32;
    // SAFETY: valid i32 out pointer.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut animations_enabled as *mut i32).cast()),
            Default::default(),
        )
    }
    .is_ok();
    ok && animations_enabled == 0
}

#[cfg(windows)]
fn high_contrast_palette() -> Palette {
    use windows::Win32::Graphics::Gdi::{
        COLOR_BTNFACE, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, COLOR_WINDOWTEXT,
        GetSysColor,
    };
    // SAFETY: GetSysColor takes system color indices and returns COLORREF.
    unsafe {
        let win_bg = Rgba::from_colorref(GetSysColor(COLOR_WINDOW));
        let win_fg = Rgba::from_colorref(GetSysColor(COLOR_WINDOWTEXT));
        let btn_bg = Rgba::from_colorref(GetSysColor(COLOR_BTNFACE));
        let muted = Rgba::from_colorref(GetSysColor(COLOR_GRAYTEXT));
        let hi_bg = Rgba::from_colorref(GetSysColor(COLOR_HIGHLIGHT));
        let hi_fg = Rgba::from_colorref(GetSysColor(COLOR_HIGHLIGHTTEXT));
        Palette {
            mode: ThemeMode::HighContrast,
            high_contrast: true,
            canvas: win_bg,
            surface: win_bg,
            surface_raised: btn_bg,
            card_selected: hi_bg,
            ink: win_fg,
            ink_muted: muted,
            ink_subtle: muted,
            hairline: win_fg.with_alpha(0.65),
            hairline_strong: win_fg,
            accent: hi_bg,
            accent_hi: hi_bg,
            accent_deep: hi_bg,
            accent_soft: hi_bg.with_alpha(0.25),
            accent_btn: hi_bg,
            accent_text: hi_fg,
            sky: hi_bg,
            live: win_fg,
            ok_text: win_fg,
            danger: hi_bg,
            warn: hi_bg,
            warn_deep: hi_bg,
            sky_stops: [win_bg, win_bg, btn_bg, btn_bg],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_tokens_cover_light_dark_and_states() {
        let light = Palette::light();
        let dark = Palette::dark();
        assert_eq!(light.accent, Rgba::hex(0x2563EB));
        assert_eq!(dark.accent, Rgba::hex(0x3B82F6));
        assert_eq!(BuddyState::from_label("Waiting for you"), BuddyState::Waiting);
        assert_eq!(BuddyState::from_label("Thinking").word(), "Thinking");
        assert_eq!(BuddyState::Waiting.dot_color(&light), light.accent);
        assert_eq!(
            BuddyState::Waiting.body_colors(&light),
            [light.accent_hi, light.accent, light.accent_deep]
        );
        assert_eq!(BuddyState::Error.dot_color(&light), light.danger);
        assert_eq!(BuddyState::Done.dot_color(&light), light.live);
    }
}
