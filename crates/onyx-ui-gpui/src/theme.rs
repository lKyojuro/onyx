//! Exact Onyx design tokens ported 1:1 from `crates/onyx-ui/ui/tokens.slint`.
//!
//! Provides Dark Graphite (default) and Light Theme palettes with the
//! steel-blue / aurora accent (`#9eafc5`), plus warm-amber LED matrix tokens
//! for the hardware-inspired activity pill.

use gpui_kit::{
    App, Background, Hsla, Pixels, Window, component::Theme, component::ThemeMode,
    linear_color_stop, linear_gradient, px, rgb, rgba, solid_background,
};
use onyx_core::ThemeMode as OnyxThemeMode;

/// Default Windows 11 Dark Fluent accent (`#60cdff`).
pub const DEFAULT_ACCENT_RGB: u32 = 0x60cdff;

/// User-selectable accent color preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentPreset {
    pub name: &'static str,
    pub hex: Option<&'static str>,
    pub preview_rgb: u32,
}

/// Curated accent presets shown in Settings (`System` resolves dynamically on a background thread).
pub const ACCENT_PRESETS: &[AccentPreset] = &[
    AccentPreset {
        name: "System",
        hex: None,
        preview_rgb: DEFAULT_ACCENT_RGB,
    },
    AccentPreset {
        name: "Windows Blue",
        hex: Some("#60CDFF"),
        preview_rgb: 0x60cdff,
    },
    AccentPreset {
        name: "Violet",
        hex: Some("#B48EFF"),
        preview_rgb: 0xb48eff,
    },
    AccentPreset {
        name: "Emerald",
        hex: Some("#4ADE80"),
        preview_rgb: 0x4ade80,
    },
    AccentPreset {
        name: "Amber",
        hex: Some("#F5B942"),
        preview_rgb: 0xf5b942,
    },
    AccentPreset {
        name: "Rose",
        hex: Some("#F472B6"),
        preview_rgb: 0xf472b6,
    },
    AccentPreset {
        name: "Coral",
        hex: Some("#FB7185"),
        preview_rgb: 0xfb7185,
    },
    AccentPreset {
        name: "Teal",
        hex: Some("#2DD4BF"),
        preview_rgb: 0x2dd4bf,
    },
    AccentPreset {
        name: "Graphite",
        hex: Some("#9EAFC5"),
        preview_rgb: 0x9eafc5,
    },
];

/// Parses an `#RRGGBB` or `RRGGBB` hex string into a 24-bit RGB integer.
#[must_use]
pub fn parse_accent_hex(hex: &str) -> Option<u32> {
    let trimmed = hex.trim();
    let raw = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if raw.len() != 6 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(raw, 16).ok()
}

/// Resolves the effective RGB accent color from an optional configured hex string,
/// falling back to the Windows DWM system accent color and finally [`DEFAULT_ACCENT_RGB`].
#[must_use]
pub fn resolve_accent_rgb(accent_hex: Option<&str>) -> u32 {
    accent_hex
        .and_then(parse_accent_hex)
        .or_else(|| {
            onyx_windows::detect_system_accent_hex()
                .as_deref()
                .and_then(parse_accent_hex)
        })
        .unwrap_or(DEFAULT_ACCENT_RGB)
}

/// Visual palette family backing [`OnyxTheme`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePalette {
    #[default]
    Standard,
    Orbit,
    Comet,
    Parallax,
    Redshift,
    Supernova,
    Halo,
    Umbra,
}

/// Metadata and swatch colors for a designer Celestial gradient theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CelestialThemeInfo {
    pub mode: OnyxThemeMode,
    pub palette: ThemePalette,
    pub name: &'static str,
    pub tagline: &'static str,
    pub is_dark: bool,
    pub preview_from: u32,
    pub preview_mid: u32,
    pub preview_to: u32,
}

/// Seven designer-crafted Celestial gradient themes.
pub const CELESTIAL_THEMES: &[CelestialThemeInfo] = &[
    CelestialThemeInfo {
        mode: OnyxThemeMode::Orbit,
        palette: ThemePalette::Orbit,
        name: "Orbit",
        tagline: "Everything falling, and never quite landing.",
        is_dark: true,
        preview_from: 0x0b1a5a,
        preview_mid: 0x2a4bff,
        preview_to: 0x9a7bff,
    },
    CelestialThemeInfo {
        mode: OnyxThemeMode::Comet,
        palette: ThemePalette::Comet,
        name: "Comet",
        tagline: "A frozen traveller with a tail of light.",
        is_dark: true,
        preview_from: 0x0e1240,
        preview_mid: 0x2e8bff,
        preview_to: 0xe8f7ff,
    },
    CelestialThemeInfo {
        mode: OnyxThemeMode::Parallax,
        palette: ThemePalette::Parallax,
        name: "Parallax",
        tagline: "How far a star is, measured by moving.",
        is_dark: true,
        preview_from: 0x1b0b3a,
        preview_mid: 0x5b2bd6,
        preview_to: 0xff7ac8,
    },
    CelestialThemeInfo {
        mode: OnyxThemeMode::Redshift,
        palette: ThemePalette::Redshift,
        name: "Redshift",
        tagline: "Light stretching as the universe pulls away.",
        is_dark: true,
        preview_from: 0x6a5a7a,
        preview_mid: 0xff6a8a,
        preview_to: 0xff1a7a,
    },
    CelestialThemeInfo {
        mode: OnyxThemeMode::Supernova,
        palette: ThemePalette::Supernova,
        name: "Supernova",
        tagline: "A star burning through everything it has, all at once.",
        is_dark: true,
        preview_from: 0x5a0820,
        preview_mid: 0xe8001c,
        preview_to: 0xff8a00,
    },
    CelestialThemeInfo {
        mode: OnyxThemeMode::Halo,
        palette: ThemePalette::Halo,
        name: "Halo",
        tagline: "A thin ring of ice light circling the moon.",
        is_dark: false,
        preview_from: 0x5bb8ff,
        preview_mid: 0xfff2d6,
        preview_to: 0x6e73f5,
    },
    CelestialThemeInfo {
        mode: OnyxThemeMode::Umbra,
        palette: ThemePalette::Umbra,
        name: "Umbra",
        tagline: "The darkest part of a shadow, where no light reaches.",
        is_dark: true,
        preview_from: 0x0b0f1a,
        preview_mid: 0x9fb3c8,
        preview_to: 0xe8a0a0,
    },
];

#[derive(Debug, Clone, Copy)]
struct CelestialSpec {
    is_dark: bool,
    bg_base: u32,
    bg_chrome: u32,
    bg_sidebar: u32,
    bg_surface: u32,
    bg_surface_alt: u32,
    bg_elevated: u32,
    bg_hover: u32,
    bg_pressed: u32,
    bg_selected: u32,
    bg_input: u32,
    bg_code: u32,
    bg_badge: u32,
    bg_led_pill: u32,
    border_subtle: u32,
    border_strong: u32,
    text_primary: u32,
    text_secondary: u32,
    text_muted: u32,
    folder_tint: u32,
    file_tint: u32,
    default_accent: u32,
    grad_tab_strip: (u32, u32),
    grad_sidebar: (u32, u32),
    grad_chrome: (u32, u32),
    grad_status_bar: (u32, u32),
    grad_accent: (u32, u32),
    grad_preview_hero: (u32, u32),
}

const fn celestial_spec(palette: ThemePalette) -> Option<CelestialSpec> {
    match palette {
        ThemePalette::Standard => None,
        ThemePalette::Orbit => Some(CelestialSpec {
            is_dark: true,
            bg_base: 0x0e1842,
            bg_chrome: 0x10215e,
            bg_sidebar: 0x12266e,
            bg_surface: 0x0c101c,
            bg_surface_alt: 0x101524,
            bg_elevated: 0x171e33,
            bg_hover: 0x192447,
            bg_pressed: 0x223261,
            bg_selected: 0x1b2957,
            bg_input: 0x090d1a,
            bg_code: 0x080b14,
            bg_badge: 0x1e2c59,
            bg_led_pill: 0x080b16,
            border_subtle: 0x263566,
            border_strong: 0x4b69cc,
            text_primary: 0xf4f6ff,
            text_secondary: 0xc2d0f2,
            text_muted: 0x8899c9,
            folder_tint: 0x8fb8ff,
            file_tint: 0xc2d0f2,
            default_accent: 0x6ea4ff,
            grad_tab_strip: (0x10246e, 0x2c1d73),
            grad_sidebar: (0x122a7a, 0x2d1b70),
            grad_chrome: (0x0e1f5e, 0x231a5e),
            grad_status_bar: (0x102163, 0x281966),
            grad_accent: (0x2a4bff, 0x9a7bff),
            grad_preview_hero: (0x101d4a, 0x231754),
        }),
        ThemePalette::Comet => Some(CelestialSpec {
            is_dark: true,
            bg_base: 0x0b2642,
            bg_chrome: 0x0c304f,
            bg_sidebar: 0x0e3a5c,
            bg_surface: 0x091119,
            bg_surface_alt: 0x0d1722,
            bg_elevated: 0x132233,
            bg_hover: 0x122940,
            bg_pressed: 0x183857,
            bg_selected: 0x12324f,
            bg_input: 0x070e16,
            bg_code: 0x060c12,
            bg_badge: 0x16334f,
            bg_led_pill: 0x060b12,
            border_subtle: 0x1c3e5e,
            border_strong: 0x3895d3,
            text_primary: 0xf0faff,
            text_secondary: 0xb8dcf5,
            text_muted: 0x7aa4c9,
            folder_tint: 0x5cd1ff,
            file_tint: 0xb8dcf5,
            default_accent: 0x4cd4ff,
            grad_tab_strip: (0x0d3a5c, 0x0b1c4d),
            grad_sidebar: (0x0f4266, 0x0b1947),
            grad_chrome: (0x0c3252, 0x0b1a45),
            grad_status_bar: (0x0c3354, 0x0b1947),
            grad_accent: (0x38d9ff, 0x2e8bff),
            grad_preview_hero: (0x0d2d4a, 0x0c1b47),
        }),
        ThemePalette::Parallax => Some(CelestialSpec {
            is_dark: true,
            bg_base: 0x261257,
            bg_chrome: 0x29135c,
            bg_sidebar: 0x2e1569,
            bg_surface: 0x110d1a,
            bg_surface_alt: 0x161122,
            bg_elevated: 0x1f1730,
            bg_hover: 0x281840,
            bg_pressed: 0x382059,
            bg_selected: 0x341a52,
            bg_input: 0x0c0914,
            bg_code: 0x0a0710,
            bg_badge: 0x321c52,
            bg_led_pill: 0x0b0812,
            border_subtle: 0x432666,
            border_strong: 0x9a4ec7,
            text_primary: 0xfff2fb,
            text_secondary: 0xe0c8f7,
            text_muted: 0xa98cc9,
            folder_tint: 0xc2a3ff,
            file_tint: 0xe0c8f7,
            default_accent: 0xff7ac8,
            grad_tab_strip: (0x2c1469, 0x631c66),
            grad_sidebar: (0x311773, 0x6e1e6b),
            grad_chrome: (0x251257, 0x521857),
            grad_status_bar: (0x28135e, 0x5c1961),
            grad_accent: (0x7c4dff, 0xff7ac8),
            grad_preview_hero: (0x261354, 0x521854),
        }),
        ThemePalette::Redshift => Some(CelestialSpec {
            is_dark: true,
            bg_base: 0x291e36,
            bg_chrome: 0x2a2038,
            bg_sidebar: 0x322742,
            bg_surface: 0x121017,
            bg_surface_alt: 0x18151f,
            bg_elevated: 0x211c2b,
            bg_hover: 0x301c33,
            bg_pressed: 0x452245,
            bg_selected: 0x421b38,
            bg_input: 0x0d0b12,
            bg_code: 0x0b090f,
            bg_badge: 0x36243d,
            bg_led_pill: 0x0c0a10,
            border_subtle: 0x4a2e4d,
            border_strong: 0xb83b72,
            text_primary: 0xf7f4fa,
            text_secondary: 0xd9cfe6,
            text_muted: 0xa397b5,
            folder_tint: 0xff6a8a,
            file_tint: 0xcbc2d9,
            default_accent: 0xff4f8b,
            grad_tab_strip: (0x2d253d, 0x6e1646),
            grad_sidebar: (0x352c47, 0x731447),
            grad_chrome: (0x261f33, 0x59143a),
            grad_status_bar: (0x282136, 0x61143e),
            grad_accent: (0xff6a8a, 0xff1a7a),
            grad_preview_hero: (0x261f33, 0x59143a),
        }),
        ThemePalette::Supernova => Some(CelestialSpec {
            is_dark: true,
            bg_base: 0x450d1a,
            bg_chrome: 0x4d0e1c,
            bg_sidebar: 0x5c1020,
            bg_surface: 0x120e10,
            bg_surface_alt: 0x181315,
            bg_elevated: 0x23191c,
            bg_hover: 0x331717,
            bg_pressed: 0x471e1b,
            bg_selected: 0x471c19,
            bg_input: 0x0d0a0b,
            bg_code: 0x0a0809,
            bg_badge: 0x3d1a1c,
            bg_led_pill: 0x0c090a,
            border_subtle: 0x592424,
            border_strong: 0xc44d2b,
            text_primary: 0xfff1e6,
            text_secondary: 0xf2cab8,
            text_muted: 0xbd8d7e,
            folder_tint: 0xff9429,
            file_tint: 0xf2cab8,
            default_accent: 0xff7a29,
            grad_tab_strip: (0x5e1022, 0x7a2b0c),
            grad_sidebar: (0x691124, 0x80300a),
            grad_chrome: (0x4c0d1c, 0x63220a),
            grad_status_bar: (0x520e1e, 0x6e260b),
            grad_accent: (0xff3b1f, 0xff9900),
            grad_preview_hero: (0x450d1a, 0x63240c),
        }),
        ThemePalette::Halo => Some(CelestialSpec {
            is_dark: false,
            bg_base: 0xdaf0ff,
            bg_chrome: 0xd6eeff,
            bg_sidebar: 0xd2ecff,
            bg_surface: 0xffffff,
            bg_surface_alt: 0xf6f9fc,
            bg_elevated: 0xffffff,
            bg_hover: 0xe3efff,
            bg_pressed: 0xcce2fa,
            bg_selected: 0xdce8ff,
            bg_input: 0xffffff,
            bg_code: 0xf0f6fa,
            bg_badge: 0xdfebf7,
            bg_led_pill: 0xffffff,
            border_subtle: 0xbdd4eb,
            border_strong: 0x7ea3d9,
            text_primary: 0x131d33,
            text_secondary: 0x344666,
            text_muted: 0x5b6f91,
            folder_tint: 0x3d7ec2,
            file_tint: 0x5b6f91,
            default_accent: 0x4f7cf7,
            grad_tab_strip: (0xc9e8ff, 0xdcd6ff),
            grad_sidebar: (0xcceaff, 0xfff1d4),
            grad_chrome: (0xd6eeff, 0xe5e0ff),
            grad_status_bar: (0xd4ecff, 0xe1dcff),
            grad_accent: (0x3ea8ff, 0x6e73f5),
            grad_preview_hero: (0xdcf0ff, 0xf2ecff),
        }),
        ThemePalette::Umbra => Some(CelestialSpec {
            is_dark: true,
            bg_base: 0x192233,
            bg_chrome: 0x1a2333,
            bg_sidebar: 0x1f2b3d,
            bg_surface: 0x0c1019,
            bg_surface_alt: 0x111622,
            bg_elevated: 0x1a2030,
            bg_hover: 0x212738,
            bg_pressed: 0x2d344a,
            bg_selected: 0x2c273b,
            bg_input: 0x090c14,
            bg_code: 0x080b12,
            bg_badge: 0x252c40,
            bg_led_pill: 0x080a10,
            border_subtle: 0x31394f,
            border_strong: 0x7c6a85,
            text_primary: 0xf5efe4,
            text_secondary: 0xcad3e0,
            text_muted: 0x8b99ad,
            folder_tint: 0xa6bad1,
            file_tint: 0xcad3e0,
            default_accent: 0xe8a0a0,
            grad_tab_strip: (0x1d283b, 0x452a45),
            grad_sidebar: (0x212e42, 0x4a2d47),
            grad_chrome: (0x182130, 0x38233a),
            grad_status_bar: (0x1a2333, 0x3e2640),
            grad_accent: (0x9fb3c8, 0xe8a0a0),
            grad_preview_hero: (0x1a2333, 0x3d2540),
        }),
    }
}

/// Maps a persisted [`OnyxThemeMode`] onto its visual [`ThemePalette`].
#[must_use]
pub const fn palette_for_mode(mode: OnyxThemeMode) -> ThemePalette {
    match mode {
        OnyxThemeMode::Dark
        | OnyxThemeMode::Oled
        | OnyxThemeMode::Light
        | OnyxThemeMode::System => ThemePalette::Standard,
        OnyxThemeMode::Orbit => ThemePalette::Orbit,
        OnyxThemeMode::Comet => ThemePalette::Comet,
        OnyxThemeMode::Parallax => ThemePalette::Parallax,
        OnyxThemeMode::Redshift => ThemePalette::Redshift,
        OnyxThemeMode::Supernova => ThemePalette::Supernova,
        OnyxThemeMode::Halo => ThemePalette::Halo,
        OnyxThemeMode::Umbra => ThemePalette::Umbra,
    }
}

/// Resolves the effective RGB accent color for `mode` and optional custom hex,
/// preferring the palette's curated accent before falling back to Windows DWM.
#[must_use]
pub fn resolve_theme_accent_rgb(mode: OnyxThemeMode, accent_hex: Option<&str>) -> u32 {
    if let Some(hex) = accent_hex.and_then(parse_accent_hex) {
        return hex;
    }
    if let Some(spec) = celestial_spec(palette_for_mode(mode)) {
        return spec.default_accent;
    }
    resolve_accent_rgb(None)
}

/// Runtime theme state mirroring `OnyxTheme` in `tokens.slint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnyxTheme {
    pub dark_mode: bool,
    pub oled_mode: bool,
    pub palette: ThemePalette,
    pub accent_rgb: u32,
}

impl Default for OnyxTheme {
    fn default() -> Self {
        Self {
            dark_mode: true,
            oled_mode: false,
            palette: ThemePalette::Standard,
            accent_rgb: DEFAULT_ACCENT_RGB,
        }
    }
}

impl OnyxTheme {
    /// Creates a theme configured for dark or light mode with the default accent.
    #[allow(dead_code)]
    #[must_use]
    pub const fn new(dark_mode: bool) -> Self {
        Self {
            dark_mode,
            oled_mode: false,
            palette: ThemePalette::Standard,
            accent_rgb: DEFAULT_ACCENT_RGB,
        }
    }

    /// Creates a pure-black OLED dark theme with the default accent.
    #[allow(dead_code)]
    #[must_use]
    pub const fn oled() -> Self {
        Self {
            dark_mode: true,
            oled_mode: true,
            palette: ThemePalette::Standard,
            accent_rgb: DEFAULT_ACCENT_RGB,
        }
    }

    /// Creates a theme configured for one of the Celestial palettes.
    #[allow(dead_code)]
    #[must_use]
    pub const fn from_palette(palette: ThemePalette) -> Self {
        if let Some(spec) = celestial_spec(palette) {
            Self {
                dark_mode: spec.is_dark,
                oled_mode: false,
                palette,
                accent_rgb: spec.default_accent,
            }
        } else {
            Self::new(true)
        }
    }

    /// Returns `true` when an atmospheric Celestial gradient theme is active.
    #[must_use]
    pub const fn is_celestial(self) -> bool {
        !matches!(self.palette, ThemePalette::Standard)
    }

    /// Synchronizes `gpui-component`'s global theme mode (for `Input`, scrollbars, and window controls).
    pub fn sync_gpui_theme(&self, window: Option<&mut Window>, cx: &mut App) {
        let mode = if self.dark_mode {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, window, cx);
    }

    // ---- Core surfaces (Windows 11 Fluent Dark / OLED / Light / Celestial) ----

    #[must_use]
    pub fn bg_base(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_base).into();
        }
        if self.oled_mode {
            rgb(0x000000).into()
        } else if self.dark_mode {
            rgb(0x191919).into()
        } else {
            rgb(0xedf1f6).into()
        }
    }

    #[must_use]
    pub fn bg_chrome(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_chrome).into();
        }
        if self.oled_mode {
            rgb(0x000000).into()
        } else if self.dark_mode {
            rgb(0x202020).into()
        } else {
            rgb(0xe4eaf2).into()
        }
    }

    #[must_use]
    pub fn bg_sidebar(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_sidebar).into();
        }
        if self.oled_mode {
            rgb(0x000000).into()
        } else if self.dark_mode {
            rgb(0x1c1c1c).into()
        } else {
            rgb(0xe8edf4).into()
        }
    }

    #[must_use]
    pub fn bg_surface(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_surface).into();
        }
        if self.oled_mode {
            rgb(0x0a0a0a).into()
        } else if self.dark_mode {
            rgb(0x242424).into()
        } else {
            rgb(0xffffff).into()
        }
    }

    #[must_use]
    pub fn bg_surface_alt(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_surface_alt).into();
        }
        if self.oled_mode {
            rgb(0x080808).into()
        } else if self.dark_mode {
            rgb(0x202020).into()
        } else {
            rgb(0xf5f7fa).into()
        }
    }

    #[must_use]
    pub fn bg_elevated(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_elevated).into();
        }
        if self.oled_mode {
            rgb(0x121212).into()
        } else if self.dark_mode {
            rgb(0x2c2c2c).into()
        } else {
            rgb(0xffffff).into()
        }
    }

    #[must_use]
    pub fn bg_hover(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_hover).into();
        }
        if self.oled_mode {
            rgb(0x181818).into()
        } else if self.dark_mode {
            rgb(0x2d2d2d).into()
        } else {
            rgb(0xdfe7f1).into()
        }
    }

    #[must_use]
    pub fn bg_pressed(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_pressed).into();
        }
        if self.oled_mode {
            rgb(0x222222).into()
        } else if self.dark_mode {
            rgb(0x383838).into()
        } else {
            rgb(0xcfdae8).into()
        }
    }

    #[must_use]
    pub fn bg_selected(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_selected).into();
        }
        if self.oled_mode {
            rgb(0x1f1f1f).into()
        } else if self.dark_mode {
            rgb(0x323232).into()
        } else {
            rgb(0xd5e0ee).into()
        }
    }

    #[must_use]
    pub fn bg_input(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_input).into();
        }
        if self.oled_mode {
            rgb(0x080808).into()
        } else if self.dark_mode {
            rgb(0x272727).into()
        } else {
            rgb(0xffffff).into()
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn bg_code(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_code).into();
        }
        if self.oled_mode {
            rgb(0x070707).into()
        } else if self.dark_mode {
            rgb(0x1b1b1b).into()
        } else {
            rgb(0xeef2f7).into()
        }
    }

    #[must_use]
    pub fn bg_badge(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_badge).into();
        }
        if self.oled_mode {
            rgb(0x161616).into()
        } else if self.dark_mode {
            rgb(0x323232).into()
        } else {
            rgb(0xdfe7f1).into()
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn bg_backdrop(self) -> Hsla {
        if self.oled_mode {
            rgba(0x000000cc).into()
        } else if self.dark_mode {
            rgba(0x000000a8).into()
        } else {
            rgba(0x202a3870).into()
        }
    }

    // ---- Borders & dividers ----

    #[must_use]
    pub fn border_subtle(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.border_subtle).into();
        }
        if self.oled_mode {
            rgb(0x1f1f1f).into()
        } else if self.dark_mode {
            rgb(0x323232).into()
        } else {
            rgb(0xcbd5e2).into()
        }
    }

    #[must_use]
    pub fn border_strong(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.border_strong).into();
        }
        if self.oled_mode {
            rgb(0x363636).into()
        } else if self.dark_mode {
            rgb(0x4d4d4d).into()
        } else {
            rgb(0x8798ac).into()
        }
    }

    #[must_use]
    pub fn border_specular(self) -> Hsla {
        if self.dark_mode {
            rgba(0xffffff14).into()
        } else {
            rgba(0xffffffb8).into()
        }
    }

    #[must_use]
    pub fn border_focus(self) -> Hsla {
        if self.dark_mode {
            self.accent_color()
        } else {
            self.accent_bright()
        }
    }

    // ---- Typography colors ----

    #[must_use]
    pub fn text_primary(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.text_primary).into();
        }
        if self.dark_mode {
            rgb(0xffffff).into()
        } else {
            rgb(0x141c29).into()
        }
    }

    #[must_use]
    pub fn text_secondary(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.text_secondary).into();
        }
        if self.dark_mode {
            rgb(0xd2d2d2).into()
        } else {
            rgb(0x3f5065).into()
        }
    }

    #[must_use]
    pub fn text_muted(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.text_muted).into();
        }
        if self.dark_mode {
            rgb(0x9e9e9e).into()
        } else {
            rgb(0x516177).into()
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn text_on_accent(self) -> Hsla {
        if self.dark_mode {
            rgb(0x000000).into()
        } else {
            rgb(0xffffff).into()
        }
    }

    // ---- Accent & semantic colors ----

    #[must_use]
    pub fn accent_color(self) -> Hsla {
        rgb(self.accent_rgb).into()
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn accent_effective(self) -> Hsla {
        self.accent_color()
    }

    #[must_use]
    pub fn accent_bright(self) -> Hsla {
        self.accent_color()
    }

    #[must_use]
    pub fn accent_subtle(self) -> Hsla {
        if self.dark_mode {
            rgba((self.accent_rgb << 8) | 0x29).into()
        } else {
            rgba((self.accent_rgb << 8) | 0x22).into()
        }
    }

    #[must_use]
    pub fn accent_border(self) -> Hsla {
        if self.dark_mode {
            rgba((self.accent_rgb << 8) | 0x6b).into()
        } else {
            rgba((self.accent_rgb << 8) | 0x77).into()
        }
    }

    #[must_use]
    pub fn folder_tint(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.folder_tint).into();
        }
        if self.dark_mode {
            rgb(0xd4d4d4).into()
        } else {
            rgb(0x465c78).into()
        }
    }

    #[must_use]
    pub fn file_tint(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.file_tint).into();
        }
        if self.dark_mode {
            rgb(0xa6a6a6).into()
        } else {
            rgb(0x516177).into()
        }
    }

    #[must_use]
    pub fn symlink_tint(self) -> Hsla {
        if self.dark_mode {
            rgb(0x7cc8ff).into()
        } else {
            rgb(0x0284c7).into()
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn success(self) -> Hsla {
        if self.dark_mode {
            rgb(0x6ccb5f).into()
        } else {
            rgb(0x15803d).into()
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn warning(self) -> Hsla {
        if self.dark_mode {
            rgb(0xf4c95d).into()
        } else {
            rgb(0xd97706).into()
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn warning_bg(self) -> Hsla {
        if self.dark_mode {
            rgba(0x332714d8).into()
        } else {
            rgb(0xfef3c7).into()
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn warning_text(self) -> Hsla {
        if self.dark_mode {
            rgb(0xfde68a).into()
        } else {
            rgb(0x92400e).into()
        }
    }

    #[must_use]
    pub fn danger(self) -> Hsla {
        if self.dark_mode {
            rgb(0xf06e96).into()
        } else {
            rgb(0xdc2626).into()
        }
    }

    #[must_use]
    pub fn danger_bg(self) -> Hsla {
        if self.dark_mode {
            rgba(0x351626d8).into()
        } else {
            rgb(0xfee2e2).into()
        }
    }

    #[allow(dead_code)]
    #[must_use]
    pub fn danger_hover(self) -> Hsla {
        if self.dark_mode {
            rgb(0xe05382).into()
        } else {
            rgb(0xb91c1c).into()
        }
    }

    // ---- Tab-bar surface matching `tab_bar.slint` ----

    #[must_use]
    pub fn bg_tab_strip(self) -> Hsla {
        if self.dark_mode {
            self.bg_sidebar()
        } else {
            self.bg_base()
        }
    }

    #[must_use]
    pub fn bg_column_header(self) -> Hsla {
        if self.is_celestial() {
            return self.bg_surface_alt();
        }
        if self.dark_mode {
            self.bg_chrome()
        } else {
            self.bg_surface_alt()
        }
    }

    /// Recessed pill surface for the hardware-inspired 7x7 LED dot-matrix pill.
    #[must_use]
    pub fn bg_led_pill(self) -> Hsla {
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_led_pill).into();
        }
        if self.oled_mode {
            rgb(0x050505).into()
        } else if self.dark_mode {
            rgb(0x141414).into()
        } else {
            rgb(0xffffff).into()
        }
    }

    // ---- Designer atmospheric gradient fills ----

    #[must_use]
    pub fn bg_workspace_frame_fill(self) -> Background {
        if let Some(spec) = celestial_spec(self.palette) {
            let (from, to) = spec.grad_sidebar;
            linear_gradient(
                160.0,
                linear_color_stop(rgb(from), 0.0),
                linear_color_stop(rgb(to), 1.0),
            )
        } else {
            solid_background(self.bg_base())
        }
    }

    #[must_use]
    pub fn bg_tab_strip_fill(self) -> Background {
        if let Some(spec) = celestial_spec(self.palette) {
            let (from, to) = spec.grad_tab_strip;
            linear_gradient(
                90.0,
                linear_color_stop(rgb(from), 0.0),
                linear_color_stop(rgb(to), 1.0),
            )
        } else {
            solid_background(self.bg_tab_strip())
        }
    }

    #[must_use]
    pub fn bg_sidebar_fill(self) -> Background {
        if let Some(spec) = celestial_spec(self.palette) {
            let (from, to) = spec.grad_sidebar;
            linear_gradient(
                170.0,
                linear_color_stop(rgb(from), 0.0),
                linear_color_stop(rgb(to), 1.0),
            )
        } else {
            solid_background(self.bg_sidebar())
        }
    }

    #[must_use]
    pub fn bg_nav_bar_fill(self) -> Background {
        if let Some(spec) = celestial_spec(self.palette) {
            let (from, to) = spec.grad_chrome;
            linear_gradient(
                90.0,
                linear_color_stop(rgb(from), 0.0),
                linear_color_stop(rgb(to), 1.0),
            )
        } else {
            solid_background(self.bg_chrome())
        }
    }

    #[must_use]
    pub fn bg_toolbar_fill(self) -> Background {
        if let Some(spec) = celestial_spec(self.palette) {
            let (from, to) = spec.grad_chrome;
            linear_gradient(
                90.0,
                linear_color_stop(rgb(from), 0.0),
                linear_color_stop(rgb(to), 1.0),
            )
        } else if self.dark_mode {
            solid_background(self.bg_chrome())
        } else {
            solid_background(self.bg_surface_alt())
        }
    }

    #[must_use]
    pub fn bg_status_bar_fill(self) -> Background {
        if let Some(spec) = celestial_spec(self.palette) {
            let (from, to) = spec.grad_status_bar;
            linear_gradient(
                90.0,
                linear_color_stop(rgb(from), 0.0),
                linear_color_stop(rgb(to), 1.0),
            )
        } else {
            solid_background(self.bg_chrome())
        }
    }

    #[must_use]
    pub fn accent_bar_vertical(self) -> Background {
        if let Some(spec) = celestial_spec(self.palette) {
            let (from, to) = spec.grad_accent;
            linear_gradient(
                180.0,
                linear_color_stop(rgb(from), 0.0),
                linear_color_stop(rgb(to), 1.0),
            )
        } else {
            solid_background(self.accent_bright())
        }
    }

    #[must_use]
    pub fn accent_bar_horizontal(self) -> Background {
        if let Some(spec) = celestial_spec(self.palette) {
            let (from, to) = spec.grad_accent;
            linear_gradient(
                90.0,
                linear_color_stop(rgb(from), 0.0),
                linear_color_stop(rgb(to), 1.0),
            )
        } else {
            solid_background(self.accent_bright())
        }
    }

    #[must_use]
    pub fn preview_hero_fill(self) -> Background {
        if let Some(spec) = celestial_spec(self.palette) {
            let (from, to) = spec.grad_preview_hero;
            linear_gradient(
                145.0,
                linear_color_stop(rgb(from), 0.0),
                linear_color_stop(rgb(to), 1.0),
            )
        } else {
            solid_background(self.bg_surface())
        }
    }
}

/// Warm-amber LED intensity levels (`0` = unlit, `4` = peak incandescent),
/// tuned for both dark obsidian pills and light frosted pills.
#[must_use]
pub fn led_color_for_theme(intensity: u8, dark_mode: bool) -> Hsla {
    if dark_mode {
        match intensity {
            0 => rgb(0x1b1510).into(),
            1 => rgb(0x4a290b).into(),
            2 => rgb(0x9c5312).into(),
            3 => rgb(0xe8871e).into(),
            _ => rgb(0xffc15e).into(),
        }
    } else {
        match intensity {
            0 => rgb(0xdce4ef).into(),
            1 => rgb(0xfde68a).into(),
            2 => rgb(0xf59e0b).into(),
            3 => rgb(0xd97706).into(),
            _ => rgb(0xb45309).into(),
        }
    }
}

/// Warm-amber LED intensity levels (`0` = unlit, `4` = peak incandescent).
#[allow(dead_code)]
#[must_use]
pub fn led_color(intensity: u8) -> Hsla {
    led_color_for_theme(intensity, true)
}

// ---- Corner radii ----

pub const RADIUS_SM: Pixels = px(5.0);
pub const RADIUS_MD: Pixels = px(8.0);
pub const RADIUS_LG: Pixels = px(12.0);

// ---- Spacing scale ----

#[allow(dead_code)]
pub const SPACE_XS: Pixels = px(4.0);
#[allow(dead_code)]
pub const SPACE_SM: Pixels = px(8.0);
#[allow(dead_code)]
pub const SPACE_MD: Pixels = px(12.0);
#[allow(dead_code)]
pub const SPACE_LG: Pixels = px(16.0);

// ---- Typography scale ----

pub const FONT_XS: Pixels = px(12.0);
pub const FONT_SM: Pixels = px(13.0);
pub const FONT_MD: Pixels = px(14.0);
#[allow(dead_code)]
pub const FONT_LG: Pixels = px(15.0);
#[allow(dead_code)]
pub const FONT_XL: Pixels = px(18.0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_and_light_tokens_differ() {
        let dark = OnyxTheme::new(true);
        let light = OnyxTheme::new(false);
        assert_ne!(dark.bg_base(), light.bg_base());
        assert_ne!(dark.bg_chrome(), light.bg_chrome());
        assert_ne!(dark.bg_surface(), light.bg_surface());
        assert_ne!(dark.text_primary(), light.text_primary());
    }

    #[test]
    fn oled_tokens_use_pure_black_surfaces() {
        let oled = OnyxTheme::oled();
        let dark = OnyxTheme::new(true);
        let black: Hsla = rgb(0x000000).into();
        assert!(oled.dark_mode);
        assert!(oled.oled_mode);
        assert_eq!(oled.bg_base(), black);
        assert_eq!(oled.bg_chrome(), black);
        assert_eq!(oled.bg_sidebar(), black);
        assert_ne!(oled.bg_base(), dark.bg_base());
        assert_ne!(oled.bg_surface(), dark.bg_surface());
        assert_ne!(oled.border_subtle(), dark.border_subtle());
    }

    #[test]
    fn parse_accent_hex_handles_valid_and_invalid_inputs() {
        assert_eq!(parse_accent_hex("#60CDFF"), Some(0x60cdff));
        assert_eq!(parse_accent_hex("b48eff"), Some(0xb48eff));
        assert_eq!(parse_accent_hex("  #4ade80 "), Some(0x4ade80));
        assert_eq!(parse_accent_hex("#12345"), None);
        assert_eq!(parse_accent_hex("#1234567"), None);
        assert_eq!(parse_accent_hex("#GGGGGG"), None);
        assert_eq!(parse_accent_hex(""), None);
    }

    #[test]
    fn celestial_themes_cover_all_palettes_with_gradients() {
        assert_eq!(CELESTIAL_THEMES.len(), 7);
        for info in CELESTIAL_THEMES {
            let theme = OnyxTheme::from_palette(info.palette);
            assert!(theme.is_celestial());
            assert_eq!(theme.dark_mode, info.is_dark);
            assert_eq!(palette_for_mode(info.mode), info.palette);
            assert_ne!(theme.bg_base(), theme.text_primary());
            assert_eq!(resolve_theme_accent_rgb(info.mode, None), theme.accent_rgb);
            let _ = theme.bg_tab_strip_fill();
            let _ = theme.bg_sidebar_fill();
            let _ = theme.bg_workspace_frame_fill();
            let _ = theme.bg_nav_bar_fill();
            let _ = theme.bg_toolbar_fill();
            let _ = theme.bg_status_bar_fill();
            let _ = theme.accent_bar_vertical();
            let _ = theme.accent_bar_horizontal();
            let _ = theme.preview_hero_fill();
        }
        assert!(!OnyxTheme::from_palette(ThemePalette::Halo).dark_mode);
        assert!(OnyxTheme::from_palette(ThemePalette::Orbit).dark_mode);
    }

    #[test]
    fn light_and_halo_use_light_led_pill_and_distinct_led_dots() {
        let halo = OnyxTheme::from_palette(ThemePalette::Halo);
        let light = OnyxTheme::new(false);
        assert!(halo.bg_led_pill().l > 0.8);
        assert!(light.bg_led_pill().l > 0.8);
        assert_ne!(led_color_for_theme(0, true), led_color_for_theme(0, false));
        // Each Celestial palette uses its own distinct gradient framing.
        let (Some(orbit), Some(comet)) = (
            celestial_spec(ThemePalette::Orbit),
            celestial_spec(ThemePalette::Comet),
        ) else {
            panic!("celestial palettes must exist");
        };
        assert_ne!(orbit.grad_tab_strip, comet.grad_tab_strip);
        assert_ne!(orbit.grad_sidebar, comet.grad_sidebar);
    }
}
