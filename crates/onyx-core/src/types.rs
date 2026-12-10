use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Monotonically increasing generation token preventing stale async results from overwriting current state.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct GenerationId(pub u64);

impl GenerationId {
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }

    #[must_use]
    pub const fn value(self) -> u64 {
        self.0
    }
}

/// Identifies a file pane in single- or dual-pane mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PaneId {
    #[default]
    Primary,
    Secondary,
}

/// File entry classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FileKind {
    #[default]
    File,
    Directory,
    Symlink,
    ReparsePoint,
    Other,
}

impl FileKind {
    #[must_use]
    pub const fn is_dir(self) -> bool {
        matches!(self, Self::Directory)
    }
}

/// Windows-compatible file attribute flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FileAttributes {
    pub hidden: bool,
    pub system: bool,
    pub readonly: bool,
    pub archive: bool,
    pub compressed: bool,
    pub encrypted: bool,
    pub reparse_point: bool,
}

/// Core representation of a filesystem item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: PathBuf,
    pub name: String,
    pub extension: Option<String>,
    pub kind: FileKind,
    pub size: u64,
    /// Unix timestamp in seconds (UTC).
    pub modified: Option<i64>,
    /// Unix timestamp in seconds (UTC).
    pub created: Option<i64>,
    pub attributes: FileAttributes,
    pub is_symlink: bool,
    pub symlink_target: Option<PathBuf>,
    pub type_label: String,
}

impl FileEntry {
    #[must_use]
    pub fn is_dir(&self) -> bool {
        self.kind.is_dir()
    }
}

/// Storage drive classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    CdRom,
    RamDisk,
    Cloud,
    Wsl,
    #[default]
    Unknown,
}

/// Metadata about a mounted drive or volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriveInfo {
    pub root: PathBuf,
    pub label: String,
    pub filesystem: String,
    pub kind: DriveKind,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

impl DriveInfo {
    #[must_use]
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }

    #[must_use]
    pub fn usage_ratio(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.used_bytes() as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        }
    }
}

/// Standard Windows known folders shown in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum KnownFolderKind {
    Home,
    Desktop,
    Downloads,
    Documents,
    Pictures,
    Music,
    Videos,
}

/// Resolved known folder location.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownFolder {
    pub kind: KnownFolderKind,
    pub name: String,
    pub path: PathBuf,
}

/// User-pinned favorite directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FavoriteItem {
    pub name: String,
    pub path: PathBuf,
}

/// File list view layout mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ViewMode {
    #[default]
    Details,
    List,
    Grid,
}

/// Grid tile icon/thumbnail size preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum GridSize {
    Small,
    #[default]
    Medium,
    Large,
    ExtraLarge,
}

impl GridSize {
    /// All presets ordered from smallest to largest.
    pub const ALL: [Self; 4] = [Self::Small, Self::Medium, Self::Large, Self::ExtraLarge];

    /// Steps up to the next larger tile preset, saturating at [`Self::ExtraLarge`].
    #[must_use]
    pub const fn step_up(self) -> Self {
        match self {
            Self::Small => Self::Medium,
            Self::Medium => Self::Large,
            Self::Large | Self::ExtraLarge => Self::ExtraLarge,
        }
    }

    /// Steps down to the next smaller tile preset, saturating at [`Self::Small`].
    #[must_use]
    pub const fn step_down(self) -> Self {
        match self {
            Self::Small | Self::Medium => Self::Small,
            Self::Large => Self::Medium,
            Self::ExtraLarge => Self::Large,
        }
    }

    /// Full display label used in Settings and tooltips.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Medium => "Medium",
            Self::Large => "Large",
            Self::ExtraLarge => "Extra Large",
        }
    }

    /// Compact toolbar button label (`S` / `M` / `L` / `XL`).
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Small => "S",
            Self::Medium => "M",
            Self::Large => "L",
            Self::ExtraLarge => "XL",
        }
    }

    /// Minimum tile width used to calculate responsive Grid column count.
    #[must_use]
    pub const fn tile_min_width(self) -> f32 {
        match self {
            Self::Small => 96.0,
            Self::Medium => 124.0,
            Self::Large => 164.0,
            Self::ExtraLarge => 212.0,
        }
    }

    /// Card height in logical pixels.
    #[must_use]
    pub const fn card_height(self) -> f32 {
        match self {
            Self::Small => 112.0,
            Self::Medium => 134.0,
            Self::Large => 170.0,
            Self::ExtraLarge => 212.0,
        }
    }

    /// Row stride in logical pixels (card height + vertical row padding).
    #[must_use]
    pub const fn row_height(self) -> f32 {
        match self {
            Self::Small => 122.0,
            Self::Medium => 144.0,
            Self::Large => 180.0,
            Self::ExtraLarge => 224.0,
        }
    }

    /// Folder/file icon glyph size in logical pixels.
    #[must_use]
    pub const fn icon_size(self) -> f32 {
        match self {
            Self::Small => 32.0,
            Self::Medium => 44.0,
            Self::Large => 64.0,
            Self::ExtraLarge => 88.0,
        }
    }

    /// Maximum thumbnail frame width in logical pixels.
    #[must_use]
    pub const fn thumb_width(self) -> f32 {
        match self {
            Self::Small => 68.0,
            Self::Medium => 88.0,
            Self::Large => 128.0,
            Self::ExtraLarge => 176.0,
        }
    }

    /// Maximum thumbnail frame / icon slot height in logical pixels.
    #[must_use]
    pub const fn thumb_height(self) -> f32 {
        match self {
            Self::Small => 44.0,
            Self::Medium => 58.0,
            Self::Large => 88.0,
            Self::ExtraLarge => 124.0,
        }
    }

    /// Raster decode resolution requested from the Shell thumbnail engine.
    #[must_use]
    pub const fn thumbnail_px(self) -> u32 {
        match self {
            Self::Small => 96,
            Self::Medium => 128,
            Self::Large => 192,
            Self::ExtraLarge => 256,
        }
    }

    /// Whether the secondary size/type caption is shown under tile names.
    #[must_use]
    pub const fn show_sub_label(self) -> bool {
        !matches!(self, Self::Small)
    }
}

/// Predefined color label tag that can be attached to files and folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileTag {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
}

impl FileTag {
    /// Ordered list of all available file tags.
    pub const ALL: [Self; 7] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Blue,
        Self::Purple,
        Self::Gray,
    ];

    /// Stable persisted identifier (used in SQLite `file_tags` and command palette IDs).
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Gray => "gray",
        }
    }

    /// Human-readable display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Red => "Red",
            Self::Orange => "Orange",
            Self::Yellow => "Yellow",
            Self::Green => "Green",
            Self::Blue => "Blue",
            Self::Purple => "Purple",
            Self::Gray => "Gray",
        }
    }

    /// Accent color encoded as `0xRRGGBB`.
    #[must_use]
    pub const fn hex_color(self) -> u32 {
        match self {
            Self::Red => 0x00EF_4444,
            Self::Orange => 0x00F9_7316,
            Self::Yellow => 0x00EA_B308,
            Self::Green => 0x0022_C55E,
            Self::Blue => 0x003B_82F6,
            Self::Purple => 0x00A8_55F7,
            Self::Gray => 0x0094_A3B8,
        }
    }

    /// Parses a persisted tag identifier case-insensitively.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "red" => Some(Self::Red),
            "orange" => Some(Self::Orange),
            "yellow" => Some(Self::Yellow),
            "green" => Some(Self::Green),
            "blue" => Some(Self::Blue),
            "purple" => Some(Self::Purple),
            "gray" | "grey" => Some(Self::Gray),
            _ => None,
        }
    }
}

/// Application visual theme mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
pub enum ThemeMode {
    #[default]
    Dark,
    Oled,
    Light,
    System,
    Umbra,
}

impl<'de> Deserialize<'de> for ThemeMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "oled" => Self::Oled,
            "light" => Self::Light,
            "system" => Self::System,
            "umbra" => Self::Umbra,
            // Legacy/removed palette names fall back gracefully to Dark.
            _ => Self::Dark,
        })
    }
}

/// User-selectable color for vector folder icons in file lists, grids, and drag previews.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FolderIconColor {
    /// Classic warm yellow-gold folder (default).
    #[default]
    Yellow,
    /// Clean crisp white folder.
    White,
    /// Deep obsidian black folder.
    Black,
    /// Neutral silver-gray folder.
    Gray,
    /// Cool cobalt blue folder.
    Blue,
    /// Soft violet-purple folder.
    Purple,
    /// Fresh emerald green folder.
    Green,
    /// Warm rose-red folder.
    Red,
    /// Vibrant tangerine orange folder.
    Orange,
}

impl FolderIconColor {
    /// All selectable folder colors in display order.
    pub const ALL: [Self; 9] = [
        Self::Yellow,
        Self::White,
        Self::Black,
        Self::Gray,
        Self::Blue,
        Self::Purple,
        Self::Green,
        Self::Red,
        Self::Orange,
    ];

    /// Human-readable label shown in Settings.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Yellow => "Yellow",
            Self::White => "White",
            Self::Black => "Black",
            Self::Gray => "Gray",
            Self::Blue => "Blue",
            Self::Purple => "Purple",
            Self::Green => "Green",
            Self::Red => "Red",
            Self::Orange => "Orange",
        }
    }

    /// Representative 24-bit RGB swatch color shown in Settings.
    #[must_use]
    pub const fn preview_rgb(self) -> u32 {
        match self {
            Self::Yellow => 0xefc158,
            Self::White => 0xf4f4f6,
            Self::Black => 0x26262c,
            Self::Gray => 0x9ca3af,
            Self::Blue => 0x60a5fa,
            Self::Purple => 0xc084fc,
            Self::Green => 0x4ade80,
            Self::Red => 0xfb7185,
            Self::Orange => 0xfb923c,
        }
    }
}

/// Visual style for vector folder icons in file lists, grids, and drag previews.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FolderIconStyle {
    /// Calm warm gold-amber folder (`#efc158` -> `#d49b35`).
    #[default]
    Warm,
    /// Monochrome dark obsidian folder (`#35353d` -> `#1c1c21`).
    Obsidian,
    /// Legacy Onyx indigo-slate folder SVG.
    Classic,
}

impl FolderIconStyle {
    /// All selectable folder icon styles in display order.
    pub const ALL: [Self; 3] = [Self::Warm, Self::Obsidian, Self::Classic];

    /// Human-readable label shown in Settings.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Warm => "Warm",
            Self::Obsidian => "Obsidian",
            Self::Classic => "Classic",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_mode_deserializes_known_and_falls_back_from_removed_palettes() {
        use serde::de::IntoDeserializer;
        let parsed: ThemeMode = ThemeMode::deserialize("Umbra".into_deserializer())
            .unwrap_or_else(|e: serde::de::value::Error| panic!("{e}"));
        assert_eq!(parsed, ThemeMode::Umbra);

        for legacy in [
            "Orbit",
            "Comet",
            "Parallax",
            "Redshift",
            "Supernova",
            "Halo",
        ] {
            let fallback: ThemeMode = ThemeMode::deserialize(legacy.into_deserializer())
                .unwrap_or_else(|e: serde::de::value::Error| panic!("{e}"));
            assert_eq!(fallback, ThemeMode::Dark);
        }
    }

    #[test]
    fn grid_size_stepping_and_metrics_scale_monotonically() {
        assert_eq!(GridSize::Small.step_down(), GridSize::Small);
        assert_eq!(GridSize::Small.step_up(), GridSize::Medium);
        assert_eq!(GridSize::Medium.step_up(), GridSize::Large);
        assert_eq!(GridSize::Large.step_up(), GridSize::ExtraLarge);
        assert_eq!(GridSize::ExtraLarge.step_up(), GridSize::ExtraLarge);
        assert!(!GridSize::Small.show_sub_label());
        assert!(GridSize::Medium.show_sub_label());
        assert!(GridSize::ExtraLarge.icon_size() > GridSize::Large.icon_size());
        assert!(GridSize::Large.icon_size() > GridSize::Medium.icon_size());
        assert!(GridSize::Medium.icon_size() > GridSize::Small.icon_size());
    }

    #[test]
    fn file_tag_roundtrips_ids_and_metadata() {
        for tag in FileTag::ALL {
            assert_eq!(FileTag::from_id(tag.id()), Some(tag));
            assert_eq!(FileTag::from_id(&tag.label().to_uppercase()), Some(tag));
            assert_ne!(tag.hex_color(), 0);
        }
        assert_eq!(FileTag::from_id("grey"), Some(FileTag::Gray));
        assert_eq!(FileTag::from_id("unknown"), None);
    }

    #[test]
    fn folder_icon_style_defaults_to_warm_and_roundtrips_serde() {
        use serde::de::IntoDeserializer;
        assert_eq!(FolderIconStyle::default(), FolderIconStyle::Warm);
        for style in FolderIconStyle::ALL {
            let parsed: FolderIconStyle =
                FolderIconStyle::deserialize(style.label().into_deserializer())
                    .unwrap_or_else(|e: serde::de::value::Error| panic!("{e}"));
            assert_eq!(parsed, style);
        }
    }
}
