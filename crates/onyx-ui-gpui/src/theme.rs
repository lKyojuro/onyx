//! Exact Onyx design tokens ported 1:1 from `crates/onyx-ui/ui/tokens.slint`.
//!
//! Provides Dark Graphite (default) and Light Theme palettes with the
//! steel-blue / aurora accent (`#9eafc5`), plus warm-amber LED matrix tokens
//! for the hardware-inspired activity pill.

use gpui_kit::{
    App, Background, Hsla, Pixels, Window, component::Theme, component::ThemeMode,
    linear_color_stop, linear_gradient, px, rgb, rgba, solid_background,
};
use onyx_config::ResolvedCustomColors;
use onyx_core::{FolderIconColor, FolderIconStyle, ThemeMode as OnyxThemeMode};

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
        name: "Obsidian Silver",
        hex: Some("#E4E4E7"),
        preview_rgb: 0xe4e4e7,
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
    Umbra,
}

/// Metadata and swatch colors for the curated Umbra gradient theme.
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

/// Curated gradient theme retained alongside Standard (`Umbra`).
pub const CELESTIAL_THEMES: &[CelestialThemeInfo] = &[CelestialThemeInfo {
    mode: OnyxThemeMode::Umbra,
    palette: ThemePalette::Umbra,
    name: "Umbra",
    tagline: "The darkest part of a shadow, where no light reaches.",
    is_dark: true,
    preview_from: 0x0b0f1a,
    preview_mid: 0x9fb3c8,
    preview_to: 0xe8a0a0,
}];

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
    pub folder_icon_style: FolderIconStyle,
    pub folder_icon_color: Option<FolderIconColor>,
    pub simple_folder_icons: bool,
    pub custom_colors: Option<ResolvedCustomColors>,
}

impl Default for OnyxTheme {
    fn default() -> Self {
        Self {
            dark_mode: true,
            oled_mode: false,
            palette: ThemePalette::Standard,
            accent_rgb: DEFAULT_ACCENT_RGB,
            folder_icon_style: FolderIconStyle::Warm,
            folder_icon_color: None,
            simple_folder_icons: false,
            custom_colors: None,
        }
    }
}

impl OnyxTheme {
    pub fn resolved_folder_icon_color(self) -> FolderIconColor {
        self.folder_icon_color
            .unwrap_or(match self.folder_icon_style {
                FolderIconStyle::Warm => FolderIconColor::Yellow,
                FolderIconStyle::Obsidian => FolderIconColor::Black,
                FolderIconStyle::Classic => FolderIconColor::Purple,
            })
    }

    /// Creates a theme configured for dark or light mode with the default accent.
    #[allow(dead_code)]
    #[must_use]
    pub const fn new(dark_mode: bool) -> Self {
        Self {
            dark_mode,
            oled_mode: false,
            palette: ThemePalette::Standard,
            accent_rgb: DEFAULT_ACCENT_RGB,
            folder_icon_style: FolderIconStyle::Warm,
            folder_icon_color: None,
            simple_folder_icons: false,
            custom_colors: None,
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
            folder_icon_style: FolderIconStyle::Warm,
            folder_icon_color: None,
            simple_folder_icons: false,
            custom_colors: None,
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
                folder_icon_style: FolderIconStyle::Warm,
                folder_icon_color: None,
                simple_folder_icons: false,
                custom_colors: None,
            }
        } else {
            Self::new(true)
        }
    }

    /// Applies optional custom `.toml` color overrides on top of this theme.
    #[must_use]
    pub fn with_custom_colors(
        mut self,
        colors: ResolvedCustomColors,
        fallback_accent_rgb: u32,
    ) -> Self {
        self.dark_mode = colors.is_dark;
        self.oled_mode = false;
        self.palette = ThemePalette::Standard;
        self.accent_rgb = colors.accent.unwrap_or(fallback_accent_rgb);
        self.custom_colors = Some(colors);
        self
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
        if let Some(c) = self.custom_colors.and_then(|cc| cc.bg_base) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_base).into();
        }
        if self.oled_mode {
            rgb(0x000000).into()
        } else if self.dark_mode {
            rgb(0x0a0a0c).into()
        } else {
            rgb(0xedf1f6).into()
        }
    }

    #[must_use]
    pub fn bg_chrome(self) -> Hsla {
        if let Some(c) = self.custom_colors.and_then(|cc| cc.bg_chrome) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_chrome).into();
        }
        if self.oled_mode {
            rgb(0x000000).into()
        } else if self.dark_mode {
            rgb(0x101013).into()
        } else {
            rgb(0xe4eaf2).into()
        }
    }

    #[must_use]
    pub fn bg_sidebar(self) -> Hsla {
        if let Some(c) = self.custom_colors.and_then(|cc| cc.bg_sidebar) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_sidebar).into();
        }
        if self.oled_mode {
            rgb(0x000000).into()
        } else if self.dark_mode {
            rgb(0x0d0d10).into()
        } else {
            rgb(0xe8edf4).into()
        }
    }

    #[must_use]
    pub fn bg_surface(self) -> Hsla {
        if let Some(c) = self.custom_colors.and_then(|cc| cc.bg_surface) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_surface).into();
        }
        if self.oled_mode {
            rgb(0x0a0a0a).into()
        } else if self.dark_mode {
            rgb(0x101013).into()
        } else {
            rgb(0xffffff).into()
        }
    }

    #[must_use]
    pub fn bg_surface_alt(self) -> Hsla {
        if let Some(c) = self.custom_colors.and_then(|cc| cc.bg_surface_alt) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_surface_alt).into();
        }
        if self.oled_mode {
            rgb(0x080808).into()
        } else if self.dark_mode {
            rgb(0x131317).into()
        } else {
            rgb(0xf5f7fa).into()
        }
    }

    #[must_use]
    pub fn bg_elevated(self) -> Hsla {
        if let Some(c) = self.custom_colors.and_then(|cc| cc.bg_elevated) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_elevated).into();
        }
        if self.oled_mode {
            rgb(0x121212).into()
        } else if self.dark_mode {
            rgb(0x151519).into()
        } else {
            rgb(0xffffff).into()
        }
    }

    #[must_use]
    pub fn bg_hover(self) -> Hsla {
        if let Some(c) = self.custom_colors.and_then(|cc| cc.bg_hover) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.bg_hover).into();
        }
        if self.oled_mode {
            rgb(0x181818).into()
        } else if self.dark_mode {
            rgba(0xffffff0b).into()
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
            rgba(0xffffff14).into()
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
            rgba(0xffffff16).into()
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
            rgba(0xffffff08).into()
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
            rgb(0x0c0c0f).into()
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
            rgba(0xffffff0f).into()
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
        if let Some(c) = self.custom_colors.and_then(|cc| cc.border_subtle) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.border_subtle).into();
        }
        if self.oled_mode {
            rgb(0x1a1a1a).into()
        } else if self.dark_mode {
            rgba(0xffffff0b).into()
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
            rgb(0x2d2d2d).into()
        } else if self.dark_mode {
            rgba(0xffffff18).into()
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
        if let Some(c) = self.custom_colors.and_then(|cc| cc.text_primary) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.text_primary).into();
        }
        if self.dark_mode {
            rgb(0xececef).into()
        } else {
            rgb(0x141c29).into()
        }
    }

    #[must_use]
    pub fn text_secondary(self) -> Hsla {
        if let Some(c) = self.custom_colors.and_then(|cc| cc.text_secondary) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.text_secondary).into();
        }
        if self.dark_mode {
            rgb(0x9898a2).into()
        } else {
            rgb(0x3f5065).into()
        }
    }

    #[must_use]
    pub fn text_muted(self) -> Hsla {
        if let Some(c) = self.custom_colors.and_then(|cc| cc.text_muted) {
            return rgb(c).into();
        }
        if let Some(spec) = celestial_spec(self.palette) {
            return rgb(spec.text_muted).into();
        }
        if self.dark_mode {
            rgb(0x5c5c66).into()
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
            rgb(0xa79bc8).into()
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
            rgb(0x9898a2).into()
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
            rgb(0x0d0d10).into()
        } else {
            rgb(0xffffff).into()
        }
    }

    // ---- Calm Obsidian Glass pill & indicator helpers ----

    /// Tactile glass-pill fill for active sidebar items and tabs.
    #[allow(dead_code)]
    #[must_use]
    pub fn glass_pill_active_fill(self) -> Background {
        if self.dark_mode {
            linear_gradient(
                180.0,
                linear_color_stop(rgba(0xffffff12), 0.0),
                linear_color_stop(rgba(0xffffff07), 1.0),
            )
        } else {
            linear_gradient(
                180.0,
                linear_color_stop(rgba(0x141c2912), 0.0),
                linear_color_stop(rgba(0x141c2908), 1.0),
            )
        }
    }

    /// Subtle hairline border for active glass pills.
    #[allow(dead_code)]
    #[must_use]
    pub fn glass_pill_border(self) -> Hsla {
        if self.dark_mode {
            rgba(0xffffff14).into()
        } else {
            rgba(0x141c2920).into()
        }
    }

    /// Translucent glass surface fill for pill inputs and filter bars.
    #[allow(dead_code)]
    #[must_use]
    pub fn glass_surface_bg(self) -> Hsla {
        if self.dark_mode {
            rgba(0xffffff08).into()
        } else {
            rgba(0xffffffcc).into()
        }
    }

    /// Calm smoke-lavender/silver folder glyph tint for sidebar entries.
    #[allow(dead_code)]
    #[must_use]
    pub fn sidebar_folder_tint(self, active: bool) -> Hsla {
        if self.dark_mode {
            if active {
                rgb(0xc4b8e6).into()
            } else {
                rgb(0xa79bc8).into()
            }
        } else if active {
            rgb(0x5c5280).into()
        } else {
            rgb(0x706694).into()
        }
    }

    /// Crisp vertical selection bar indicator color.
    #[allow(dead_code)]
    #[must_use]
    pub fn selection_indicator(self) -> Hsla {
        if self.dark_mode && matches!(self.palette, ThemePalette::Standard) {
            rgba(0xffffffb8).into()
        } else {
            self.accent_bright()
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

    #[allow(dead_code)]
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
#[allow(dead_code)]
pub const RADIUS_XL: Pixels = px(16.0);
#[allow(dead_code)]
pub const RADIUS_PILL: Pixels = px(999.0);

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
    fn umbra_theme_provides_gradient_fills() {
        assert_eq!(CELESTIAL_THEMES.len(), 1);
        let info = CELESTIAL_THEMES[0];
        assert_eq!(info.palette, ThemePalette::Umbra);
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
        assert!(theme.dark_mode);
    }

    #[test]
    fn light_uses_light_led_pill_and_distinct_led_dots() {
        let light = OnyxTheme::new(false);
        assert!(light.bg_led_pill().l > 0.8);
        assert_ne!(led_color_for_theme(0, true), led_color_for_theme(0, false));
        let Some(umbra) = celestial_spec(ThemePalette::Umbra) else {
            panic!("umbra palette must exist");
        };
        assert_ne!(umbra.grad_tab_strip.0, umbra.grad_tab_strip.1);
        assert_ne!(umbra.grad_sidebar.0, umbra.grad_sidebar.1);
    }

    #[test]
    fn custom_colors_override_base_surfaces_and_accent() {
        let colors = ResolvedCustomColors {
            is_dark: true,
            bg_base: Some(0x1E222A),
            accent: Some(0x88C0D0),
            ..Default::default()
        };
        let themed = OnyxTheme::new(false).with_custom_colors(colors, DEFAULT_ACCENT_RGB);
        assert!(themed.dark_mode);
        assert!(!themed.oled_mode);
        assert_eq!(themed.bg_base(), rgb(0x1E222A).into());
        assert_eq!(themed.accent_rgb, 0x88C0D0);
    }

    #[test]
    fn obsidian_glass_dark_tokens_match_design_spec() {
        let dark = OnyxTheme::new(true);
        let light = OnyxTheme::new(false);
        assert_eq!(dark.bg_base(), rgb(0x0a0a0c).into());
        assert_eq!(dark.bg_surface(), rgb(0x101013).into());
        assert_eq!(dark.text_primary(), rgb(0xececef).into());
        assert_eq!(dark.folder_tint(), rgb(0xa79bc8).into());

        let _ = dark.glass_pill_active_fill();
        let _ = light.glass_pill_active_fill();
        assert_ne!(dark.glass_pill_border(), light.glass_pill_border());
        assert_ne!(dark.glass_surface_bg(), light.glass_surface_bg());
        assert_ne!(
            dark.sidebar_folder_tint(true),
            dark.sidebar_folder_tint(false)
        );
        assert_ne!(
            light.sidebar_folder_tint(true),
            light.sidebar_folder_tint(false)
        );
        assert_ne!(dark.selection_indicator(), light.selection_indicator());
    }
}
