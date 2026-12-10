use crate::keybindings::KeyBindingsConfig;
use onyx_core::{
    FavoriteItem, FolderIconColor, FolderIconStyle, GridSize, GroupByMode, SortSpec, ThemeMode,
    ViewMode,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of recent locations retained in [`AppConfig::recent_locations`].
pub const MAX_RECENT_LOCATIONS: usize = 20;

/// Default terminal profile identifier (`"wt"` = Windows Terminal).
pub const DEFAULT_TERMINAL: &str = "wt";

/// Supported terminal profile identifiers for [`AppConfig::default_terminal`].
pub const SUPPORTED_TERMINALS: &[&str] = &["wt", "pwsh", "cmd"];

/// Strategy for background folder size calculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderSizeMode {
    /// Automatically compute recursive folder sizes in the background when opening directories.
    #[default]
    Auto,
    /// Show cached folder sizes immediately and scan folders only when explicitly requested.
    OnDemand,
    /// Never calculate or display background folder sizes.
    Off,
}

impl FolderSizeMode {
    /// Ordered list of all modes for settings controls.
    pub const ALL: [Self; 3] = [Self::Auto, Self::OnDemand, Self::Off];

    /// Display label used in the Settings overlay.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::OnDemand => "On Demand",
            Self::Off => "Off",
        }
    }
}

/// Vertical spacing density for the file details list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiDensity {
    Compact,
    #[default]
    Cozy,
    Comfortable,
}

impl UiDensity {
    /// Ordered variants shown in Settings.
    pub const ALL: [Self; 3] = [Self::Compact, Self::Cozy, Self::Comfortable];

    /// Row height in logical pixels for details lists and scroll math.
    #[must_use]
    pub const fn row_height_px(self) -> f32 {
        match self {
            Self::Compact => 26.0,
            Self::Cozy => 33.0,
            Self::Comfortable => 40.0,
        }
    }

    /// Leading file/folder icon size in logical pixels for details rows.
    #[must_use]
    pub const fn icon_size_px(self) -> f32 {
        match self {
            Self::Compact => 18.0,
            Self::Cozy => 22.0,
            Self::Comfortable => 24.0,
        }
    }

    /// Human-readable label shown in Settings and notifications.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Cozy => "Cozy",
            Self::Comfortable => "Comfortable",
        }
    }
}

/// User-configured external application for opening directories from the context menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomFolderApp {
    pub name: String,
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
}

/// Persistent user configuration for Onyx.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub theme: ThemeMode,
    pub accent_hex: Option<String>,
    /// Visual style for vector folder icons (`Warm`, `Obsidian`, `Classic`).
    #[serde(default)]
    pub folder_icon_style: FolderIconStyle,
    /// Optional color override for folder icons in the file list and grid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_icon_color: Option<FolderIconColor>,
    /// When `true`, renders file-list folders in the clean flat Simple design (with empty & full states).
    #[serde(default)]
    pub simple_folder_icons: bool,
    pub show_hidden: bool,
    pub show_system: bool,
    pub default_view: ViewMode,
    #[serde(default)]
    pub grid_size: GridSize,
    pub dual_pane_default: bool,
    pub show_preview_pane: bool,
    #[serde(default = "default_true")]
    pub calculate_folder_sizes: bool,
    #[serde(default)]
    pub folder_size_mode: Option<FolderSizeMode>,
    #[serde(default = "default_terminal_value")]
    pub default_terminal: String,
    pub favorites: Vec<FavoriteItem>,
    pub excluded_index_dirs: Vec<PathBuf>,
    /// Whether the persistent search index is enabled on startup.
    pub indexed_search: bool,
    /// Keep Onyx warm in the Windows system tray when the window is closed.
    #[serde(default)]
    pub keep_running_in_background: bool,
    /// Automatically start Onyx in background tray mode when signing in to Windows.
    #[serde(default)]
    pub launch_at_startup: bool,
    /// Customizable keyboard shortcuts and multi-key chord overrides.
    #[serde(default)]
    pub keybindings: KeyBindingsConfig,
    /// Vertical density preset for the file list (`Compact`, `Cozy`, `Comfortable`).
    #[serde(default)]
    pub ui_density: UiDensity,
    /// Active custom `.toml` theme identifier (file stem under `<config_dir>/themes/`).
    #[serde(default)]
    pub custom_theme: Option<String>,
    /// User-saved workspace panel/split presets.
    #[serde(default)]
    pub workspace_presets: Vec<WorkspacePreset>,
    /// Saved remote FTP / SFTP connection profiles (credentials stored only in memory or SSH agent).
    #[serde(default)]
    pub remote_connections: Vec<RemoteConnectionProfile>,
    /// User-defined external applications for opening directories ("Open in ...").
    #[serde(default)]
    pub open_folder_apps: Vec<CustomFolderApp>,
    /// Verify copied/moved files byte-for-byte against their source before completing.
    #[serde(default)]
    pub verify_transfers: bool,
    /// Whether the docked shell follows folder changes in its original tab when it is idle.
    #[serde(default = "default_true")]
    pub terminal_follow_folder: bool,
    /// Font size of the docked terminal's grid in logical pixels, rewritten by the panel's zoom
    /// shortcuts and clamped to
    /// `[MIN_TERMINAL_FONT_SIZE, MAX_TERMINAL_FONT_SIZE]` whenever it is read.
    #[serde(default = "default_terminal_font_size_value")]
    pub terminal_font_size: f32,
    /// Monospace face of the docked terminal's grid.
    #[serde(default)]
    pub terminal_font_family: TerminalFontFamily,
    pub recent_locations: Vec<PathBuf>,
}

fn default_terminal_value() -> String {
    DEFAULT_TERMINAL.to_string()
}

fn default_terminal_font_size_value() -> f32 {
    DEFAULT_TERMINAL_FONT_SIZE
}

const fn default_true() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::default(),
            accent_hex: None,
            folder_icon_style: FolderIconStyle::default(),
            folder_icon_color: None,
            simple_folder_icons: false,
            show_hidden: false,
            show_system: false,
            default_view: ViewMode::default(),
            grid_size: GridSize::default(),
            dual_pane_default: false,
            show_preview_pane: true,
            calculate_folder_sizes: true,
            folder_size_mode: None,
            default_terminal: default_terminal_value(),
            favorites: Vec::new(),
            excluded_index_dirs: Vec::new(),
            indexed_search: false,
            keep_running_in_background: false,
            launch_at_startup: false,
            keybindings: KeyBindingsConfig::default(),
            ui_density: UiDensity::default(),
            custom_theme: None,
            workspace_presets: Vec::new(),
            remote_connections: Vec::new(),
            open_folder_apps: Vec::new(),
            verify_transfers: false,
            terminal_follow_folder: true,
            terminal_font_size: DEFAULT_TERMINAL_FONT_SIZE,
            terminal_font_family: TerminalFontFamily::default(),
            recent_locations: Vec::new(),
        }
    }
}

impl AppConfig {
    /// Returns the effective folder size calculation mode, honouring legacy `calculate_folder_sizes`
    /// when `folder_size_mode` was not explicitly saved.
    #[must_use]
    pub const fn effective_folder_size_mode(&self) -> FolderSizeMode {
        match self.folder_size_mode {
            Some(mode) => mode,
            None => {
                if self.calculate_folder_sizes {
                    FolderSizeMode::Auto
                } else {
                    FolderSizeMode::Off
                }
            }
        }
    }

    /// Updates both `folder_size_mode` and legacy `calculate_folder_sizes` consistently.
    pub fn set_folder_size_mode(&mut self, mode: FolderSizeMode) {
        self.folder_size_mode = Some(mode);
        self.calculate_folder_sizes = mode != FolderSizeMode::Off;
    }

    /// Font size of the docked terminal's grid, clamped into the supported zoom range.
    #[must_use]
    pub fn clamped_terminal_font_size(&self) -> f32 {
        clamp_terminal_font_size(self.terminal_font_size)
    }

    /// Returns the normalized terminal profile identifier (`"wt"`, `"pwsh"`, or `"cmd"`).
    #[must_use]
    pub fn normalized_terminal(&self) -> &str {
        match self.default_terminal.trim().to_ascii_lowercase().as_str() {
            "pwsh" => "pwsh",
            "cmd" => "cmd",
            _ => DEFAULT_TERMINAL,
        }
    }

    /// Sets the default terminal profile if recognized, falling back to `"wt"`.
    pub fn set_default_terminal(&mut self, value: &str) {
        self.default_terminal = match value.trim().to_ascii_lowercase().as_str() {
            "pwsh" | "powershell" => "pwsh".to_string(),
            "cmd" | "command-prompt" => "cmd".to_string(),
            _ => DEFAULT_TERMINAL.to_string(),
        };
    }

    /// Adds a directory to `excluded_index_dirs` if not already present.
    /// Returns `true` if a new entry was inserted.
    pub fn add_excluded_index_dir(&mut self, path: PathBuf) -> bool {
        if path.as_os_str().is_empty()
            || self
                .excluded_index_dirs
                .iter()
                .any(|existing| paths_equal(existing, &path))
        {
            return false;
        }
        self.excluded_index_dirs.push(path);
        true
    }

    /// Removes all entries matching `path` from `excluded_index_dirs`.
    /// Returns `true` if at least one entry was removed.
    pub fn remove_excluded_index_dir(&mut self, path: &Path) -> bool {
        let before = self.excluded_index_dirs.len();
        self.excluded_index_dirs
            .retain(|existing| !paths_equal(existing, path));
        self.excluded_index_dirs.len() != before
    }

    /// Adds a favorite directory, updating the display name if the path already exists.
    pub fn add_favorite(&mut self, item: FavoriteItem) {
        if let Some(existing) = self
            .favorites
            .iter_mut()
            .find(|fav| paths_equal(&fav.path, &item.path))
        {
            existing.name = item.name;
            existing.path = item.path;
        } else {
            self.favorites.push(item);
        }
    }

    /// Removes all favorites matching `path`. Returns `true` if at least one entry was removed.
    pub fn remove_favorite(&mut self, path: &Path) -> bool {
        let before = self.favorites.len();
        self.favorites.retain(|fav| !paths_equal(&fav.path, path));
        self.favorites.len() != before
    }

    /// Records a visited location at the front of `recent_locations`, deduplicating
    /// and bounding the list to [`MAX_RECENT_LOCATIONS`] (20) entries.
    pub fn record_recent(&mut self, path: PathBuf) {
        self.recent_locations
            .retain(|existing| !paths_equal(existing, &path));
        self.recent_locations.insert(0, path);
        self.recent_locations.truncate(MAX_RECENT_LOCATIONS);
    }
}

/// Default logical width of the sidebar in pixels.
pub const DEFAULT_SIDEBAR_WIDTH: f32 = 226.0;
/// Minimum logical width of the sidebar in pixels.
pub const MIN_SIDEBAR_WIDTH: f32 = 180.0;
/// Maximum logical width of the sidebar in pixels.
pub const MAX_SIDEBAR_WIDTH: f32 = 400.0;

/// Default logical width of the preview pane in single-pane mode.
pub const DEFAULT_PREVIEW_WIDTH_SINGLE: f32 = 310.0;
/// Default logical width of the preview pane in dual-pane mode.
pub const DEFAULT_PREVIEW_WIDTH_DUAL: f32 = 264.0;
/// Minimum logical width of the preview pane in pixels.
pub const MIN_PREVIEW_WIDTH: f32 = 220.0;
/// Maximum logical width of the preview pane in pixels.
pub const MAX_PREVIEW_WIDTH: f32 = 480.0;

/// Default logical height of the docked terminal panel in pixels.
pub const DEFAULT_TERMINAL_HEIGHT: f32 = 240.0;
/// Minimum logical height of the docked terminal panel in pixels.
pub const MIN_TERMINAL_HEIGHT: f32 = 96.0;
/// Maximum logical height of the docked terminal panel in pixels.
pub const MAX_TERMINAL_HEIGHT: f32 = 800.0;

/// Default logical width of the terminal panel when it is docked left or right.
pub const DEFAULT_TERMINAL_WIDTH: f32 = 380.0;
/// Minimum logical width of a side-docked terminal panel in pixels; narrower grids stop being
/// readable.
pub const MIN_TERMINAL_WIDTH: f32 = 240.0;
/// Maximum logical width of a side-docked terminal panel in pixels.
pub const MAX_TERMINAL_WIDTH: f32 = 720.0;

/// Monospace face the docked terminal's grid paints with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalFontFamily {
    /// Cascadia Mono, shipped with Windows Terminal on Windows 11.
    #[default]
    CascadiaMono,
    /// Consolas, present on every Windows install.
    Consolas,
}

impl TerminalFontFamily {
    /// Every choice, in the order the settings overlay offers them.
    pub const ALL: [Self; 2] = [Self::CascadiaMono, Self::Consolas];

    /// Family name handed to the text system.
    #[must_use]
    pub const fn family(self) -> &'static str {
        match self {
            Self::CascadiaMono => "Cascadia Mono",
            Self::Consolas => "Consolas",
        }
    }

    /// Family painted when [`family`](Self::family) is not installed; the two are each other's
    /// fallback, so a grid always has a monospace face.
    #[must_use]
    pub const fn fallback(self) -> &'static str {
        match self {
            Self::CascadiaMono => Self::Consolas.family(),
            Self::Consolas => Self::CascadiaMono.family(),
        }
    }

    /// Label shown in the settings overlay.
    #[must_use]
    pub const fn label(self) -> &'static str {
        self.family()
    }

    /// The other choice, for the "cycle" control.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::CascadiaMono => Self::Consolas,
            Self::Consolas => Self::CascadiaMono,
        }
    }
}

/// Default font size of the docked terminal's grid, in logical pixels.
pub const DEFAULT_TERMINAL_FONT_SIZE: f32 = 12.5;
/// Smallest font size the terminal grid zooms down to; below this a cell stops being legible.
pub const MIN_TERMINAL_FONT_SIZE: f32 = 8.0;
/// Largest font size the terminal grid zooms up to; above this a side dock holds too few columns.
pub const MAX_TERMINAL_FONT_SIZE: f32 = 28.0;
/// Font size one zoom-in or zoom-out keystroke adds or removes, in logical pixels.
pub const TERMINAL_FONT_SIZE_STEP: f32 = 1.0;

/// Default split ratio between the primary and secondary file panes.
pub const DEFAULT_PANE_SPLIT_RATIO: f32 = 0.5;
/// Minimum split ratio for the primary file pane.
pub const MIN_PANE_SPLIT_RATIO: f32 = 0.15;
/// Maximum split ratio for the primary file pane.
pub const MAX_PANE_SPLIT_RATIO: f32 = 0.85;

/// Stable sidebar group identifier for Favorites.
pub const SIDEBAR_GROUP_FAVORITES: &str = "favorites";
/// Stable sidebar group identifier for Quick Access.
pub const SIDEBAR_GROUP_QUICK_ACCESS: &str = "quick_access";
/// Stable sidebar group identifier for Drives.
pub const SIDEBAR_GROUP_DRIVES: &str = "drives";
/// Stable sidebar group identifier for Cloud Storage providers (OneDrive, iCloud, Dropbox, ...).
pub const SIDEBAR_GROUP_CLOUD: &str = "cloud";
/// Stable sidebar group identifier for Linux / WSL distributions.
pub const SIDEBAR_GROUP_LINUX: &str = "linux";
/// Stable sidebar group identifier for Network locations / shares.
pub const SIDEBAR_GROUP_NETWORK: &str = "network";
/// Stable sidebar group identifier for Remote (FTP / SFTP) server profiles.
pub const SIDEBAR_GROUP_REMOTE: &str = "remote";
/// Stable sidebar group identifier for Color Tags.
pub const SIDEBAR_GROUP_TAGS: &str = "tags";
/// All valid sidebar group identifiers.
pub const VALID_SIDEBAR_GROUPS: &[&str] = &[
    SIDEBAR_GROUP_FAVORITES,
    SIDEBAR_GROUP_QUICK_ACCESS,
    SIDEBAR_GROUP_DRIVES,
    SIDEBAR_GROUP_CLOUD,
    SIDEBAR_GROUP_LINUX,
    SIDEBAR_GROUP_NETWORK,
    SIDEBAR_GROUP_REMOTE,
    SIDEBAR_GROUP_TAGS,
];

/// Saved FTP / SFTP connection profile persisted in `config.toml` without plaintext secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteConnectionProfile {
    pub name: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default = "default_remote_initial_path")]
    pub initial_path: String,
    #[serde(default)]
    pub key_path: Option<String>,
}

fn default_remote_initial_path() -> String {
    "/".to_string()
}

impl RemoteConnectionProfile {
    /// Parses `protocol` (`"ftp"` / `"sftp"`) and builds a [`onyx_core::RemoteVirtualPath`].
    #[must_use]
    pub fn to_virtual_path(&self) -> Option<onyx_core::RemoteVirtualPath> {
        let proto = onyx_core::RemoteProtocol::from_scheme(&self.protocol)?;
        onyx_core::RemoteVirtualPath::new(
            proto,
            (!self.username.trim().is_empty()).then(|| self.username.clone()),
            self.host.clone(),
            Some(self.port),
            &self.initial_path,
        )
    }

    /// Concise display label shown in the Sidebar Remote list.
    #[must_use]
    pub fn display_label(&self) -> String {
        let trimmed = self.name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        let proto = onyx_core::RemoteProtocol::from_scheme(&self.protocol)
            .map_or("REMOTE", onyx_core::RemoteProtocol::label);
        if self.username.trim().is_empty() {
            format!("{} ({proto})", self.host)
        } else {
            format!("{}@{} ({proto})", self.username, self.host)
        }
    }
}

/// Maximum number of per-folder view overrides retained in [`SessionState::folder_views`].
pub const MAX_FOLDER_VIEW_OVERRIDES: usize = 256;

/// Dock side for the preview pane relative to the file panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewSide {
    Left,
    #[default]
    Right,
}

impl PreviewSide {
    /// Returns the opposite dock side.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

/// Dock side of the terminal panel: the bottom edge (the classic dock row) or one of the two
/// side columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalDock {
    /// Panel row below the workspace, above the status bar.
    #[default]
    Bottom,
    /// Panel column on the left edge, before the sidebar.
    Left,
    /// Panel column on the right edge, after the preview pane.
    Right,
}

impl TerminalDock {
    /// Docks the header button and the palette entries cycle through, in order.
    pub const ALL: [Self; 3] = [Self::Bottom, Self::Left, Self::Right];

    /// Returns the next dock in [`Self::ALL`] order, wrapping back to [`Self::Bottom`].
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Bottom => Self::Left,
            Self::Left => Self::Right,
            Self::Right => Self::Bottom,
        }
    }

    /// Whether the panel takes a side column instead of the bottom row.
    ///
    /// A side dock trades panel width for the file panes' width, while the bottom dock trades
    /// panel height for their height.
    #[must_use]
    pub const fn is_side(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    /// Display label used by the header tooltip, the command palette and status messages.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bottom => "Bottom",
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }
}

/// Direction in which dual file panes split the workspace area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitOrientation {
    #[default]
    Vertical,
    Horizontal,
}

impl SplitOrientation {
    /// Returns the opposite split orientation.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Vertical => Self::Horizontal,
            Self::Horizontal => Self::Vertical,
        }
    }

    /// Display label used in settings and status notifications.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Vertical => "Vertical",
            Self::Horizontal => "Horizontal",
        }
    }
}

/// User-saved panel/split layout preset persisted in `config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspacePreset {
    pub name: String,
    pub dual_pane: bool,
    #[serde(default)]
    pub split_orientation: SplitOrientation,
    pub split_ratio: f32,
    pub sidebar_visible: bool,
    pub preview_visible: bool,
    #[serde(default)]
    pub preview_side: PreviewSide,
    /// Optional primary pane path (local, UNC/SMB, or `sftp://` / `ftp://`) restored with the preset.
    #[serde(default)]
    pub primary_path: Option<PathBuf>,
    /// Optional secondary pane path restored when `dual_pane` is enabled.
    #[serde(default)]
    pub secondary_path: Option<PathBuf>,
}

/// Clamps a sidebar width to `[MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH]`, falling back to
/// [`DEFAULT_SIDEBAR_WIDTH`] if non-finite.
#[must_use]
pub fn clamp_sidebar_width(width: f32) -> f32 {
    if width.is_finite() {
        width.clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH)
    } else {
        DEFAULT_SIDEBAR_WIDTH
    }
}

/// Clamps an optional preview width to `[MIN_PREVIEW_WIDTH, MAX_PREVIEW_WIDTH]`, dropping
/// non-finite values.
#[must_use]
pub fn clamp_preview_width(width: Option<f32>) -> Option<f32> {
    width
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(MIN_PREVIEW_WIDTH, MAX_PREVIEW_WIDTH))
}

/// Clamps an optional terminal panel height to `[MIN_TERMINAL_HEIGHT, MAX_TERMINAL_HEIGHT]`,
/// dropping non-finite values.
#[must_use]
pub fn clamp_terminal_height(height: Option<f32>) -> Option<f32> {
    height
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(MIN_TERMINAL_HEIGHT, MAX_TERMINAL_HEIGHT))
}

/// Clamps an optional terminal panel width (side docks) to
/// `[MIN_TERMINAL_WIDTH, MAX_TERMINAL_WIDTH]`, dropping non-finite values.
#[must_use]
pub fn clamp_terminal_width(width: Option<f32>) -> Option<f32> {
    width
        .filter(|value| value.is_finite())
        .map(|value| value.clamp(MIN_TERMINAL_WIDTH, MAX_TERMINAL_WIDTH))
}

/// Clamps a terminal font size to `[MIN_TERMINAL_FONT_SIZE, MAX_TERMINAL_FONT_SIZE]`, falling
/// back to [`DEFAULT_TERMINAL_FONT_SIZE`] if non-finite.
///
/// A `config.toml` written by hand (or by an older build) can hold anything, and the font size
/// drives both the shaped cell metrics and the pseudo console's column count, so it is clamped
/// on every read instead of being trusted.
#[must_use]
pub fn clamp_terminal_font_size(size: f32) -> f32 {
    if size.is_finite() {
        size.clamp(MIN_TERMINAL_FONT_SIZE, MAX_TERMINAL_FONT_SIZE)
    } else {
        DEFAULT_TERMINAL_FONT_SIZE
    }
}

/// Font size `steps` zoom steps away from `current`, clamped into the supported range.
///
/// Zoom step counting lives here so the panel's shortcuts, the settings row and its reset entry
/// cannot drift apart: `Ctrl+plus` is one step up, `Ctrl+minus` one step down and `Ctrl+0` is
/// [`DEFAULT_TERMINAL_FONT_SIZE`] directly, not a step.
#[must_use]
pub fn step_terminal_font_size(current: f32, steps: i32) -> f32 {
    let step = TERMINAL_FONT_SIZE_STEP * steps as f32;
    clamp_terminal_font_size(clamp_terminal_font_size(current) + step)
}

/// Clamps a dual-pane split ratio to `[MIN_PANE_SPLIT_RATIO, MAX_PANE_SPLIT_RATIO]`,
/// falling back to [`DEFAULT_PANE_SPLIT_RATIO`] if non-finite.
#[must_use]
pub fn clamp_pane_split_ratio(ratio: f32) -> f32 {
    if ratio.is_finite() {
        ratio.clamp(MIN_PANE_SPLIT_RATIO, MAX_PANE_SPLIT_RATIO)
    } else {
        DEFAULT_PANE_SPLIT_RATIO
    }
}

/// Default logical width of the Details `Date modified` column in pixels.
pub const DEFAULT_COL_DATE_WIDTH: f32 = 144.0;
pub const MIN_COL_DATE_WIDTH: f32 = 96.0;
pub const MAX_COL_DATE_WIDTH: f32 = 260.0;

/// Default logical width of the Details `Type` column in pixels.
pub const DEFAULT_COL_TYPE_WIDTH: f32 = 120.0;
pub const MIN_COL_TYPE_WIDTH: f32 = 76.0;
pub const MAX_COL_TYPE_WIDTH: f32 = 240.0;

/// Default logical width of the Details `Size` column in pixels.
pub const DEFAULT_COL_SIZE_WIDTH: f32 = 92.0;
pub const MIN_COL_SIZE_WIDTH: f32 = 68.0;
pub const MAX_COL_SIZE_WIDTH: f32 = 180.0;

/// Clamps the Details `Date modified` column width.
#[must_use]
pub fn clamp_col_date_width(width: f32) -> f32 {
    if width.is_finite() {
        width.clamp(MIN_COL_DATE_WIDTH, MAX_COL_DATE_WIDTH)
    } else {
        DEFAULT_COL_DATE_WIDTH
    }
}

/// Clamps the Details `Type` column width.
#[must_use]
pub fn clamp_col_type_width(width: f32) -> f32 {
    if width.is_finite() {
        width.clamp(MIN_COL_TYPE_WIDTH, MAX_COL_TYPE_WIDTH)
    } else {
        DEFAULT_COL_TYPE_WIDTH
    }
}

/// Clamps the Details `Size` column width.
#[must_use]
pub fn clamp_col_size_width(width: f32) -> f32 {
    if width.is_finite() {
        width.clamp(MIN_COL_SIZE_WIDTH, MAX_COL_SIZE_WIDTH)
    } else {
        DEFAULT_COL_SIZE_WIDTH
    }
}

/// File list column identifiers for Details view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileColumn {
    Name,
    Modified,
    Kind,
    Size,
}

impl FileColumn {
    /// Returns all supported columns in default display order.
    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[Self::Name, Self::Modified, Self::Kind, Self::Size]
    }

    /// Returns `true` if this column is mandatory and anchored at index 0.
    #[must_use]
    pub const fn is_required(self) -> bool {
        matches!(self, Self::Name)
    }

    /// Returns the default pixel width for resizable metadata columns, or `None` for `Name`.
    #[must_use]
    pub const fn default_width(self) -> Option<f32> {
        match self {
            Self::Name => None,
            Self::Modified => Some(DEFAULT_COL_DATE_WIDTH),
            Self::Kind => Some(DEFAULT_COL_TYPE_WIDTH),
            Self::Size => Some(DEFAULT_COL_SIZE_WIDTH),
        }
    }

    /// Clamps `width` to the valid bounds for this column.
    #[must_use]
    pub fn clamp_width(self, width: f32) -> f32 {
        match self {
            Self::Name => 200.0,
            Self::Modified => clamp_col_date_width(width),
            Self::Kind => clamp_col_type_width(width),
            Self::Size => clamp_col_size_width(width),
        }
    }

    /// Returns the human-readable header label for this column.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Modified => "Date modified",
            Self::Kind => "Type",
            Self::Size => "Size",
        }
    }
}

/// Visibility and width configuration for a single Details view column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnSpec {
    pub id: FileColumn,
    pub visible: bool,
    pub width: Option<f32>,
}

impl Default for ColumnSpec {
    fn default() -> Self {
        Self {
            id: FileColumn::Name,
            visible: true,
            width: None,
        }
    }
}

/// Ordered column layout configuration for Details view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnConfig {
    pub columns: Vec<ColumnSpec>,
}

impl Default for ColumnConfig {
    fn default() -> Self {
        Self {
            columns: vec![
                ColumnSpec {
                    id: FileColumn::Name,
                    visible: true,
                    width: None,
                },
                ColumnSpec {
                    id: FileColumn::Modified,
                    visible: true,
                    width: Some(DEFAULT_COL_DATE_WIDTH),
                },
                ColumnSpec {
                    id: FileColumn::Kind,
                    visible: true,
                    width: Some(DEFAULT_COL_TYPE_WIDTH),
                },
                ColumnSpec {
                    id: FileColumn::Size,
                    visible: true,
                    width: Some(DEFAULT_COL_SIZE_WIDTH),
                },
            ],
        }
    }
}

impl ColumnConfig {
    /// Deduplicates columns, anchors `Name` at index 0 (`visible = true`, `width = None`),
    /// appends any missing columns with defaults, and clamps finite non-`Name` widths.
    pub fn sanitize(&mut self) {
        let raw = std::mem::take(&mut self.columns);
        let mut sanitized = Vec::with_capacity(FileColumn::all().len());
        sanitized.push(ColumnSpec {
            id: FileColumn::Name,
            visible: true,
            width: None,
        });

        for spec in raw {
            if spec.id.is_required() || sanitized.iter().any(|existing| existing.id == spec.id) {
                continue;
            }
            let width = match spec.width {
                Some(w) if w.is_finite() => Some(spec.id.clamp_width(w)),
                _ => spec.id.default_width(),
            };
            sanitized.push(ColumnSpec {
                id: spec.id,
                visible: spec.visible,
                width,
            });
        }

        for &col in FileColumn::all() {
            if !sanitized.iter().any(|existing| existing.id == col) {
                sanitized.push(ColumnSpec {
                    id: col,
                    visible: true,
                    width: col.default_width(),
                });
            }
        }

        self.columns = sanitized;
    }

    /// Returns the effective clamped width for `col`.
    #[must_use]
    pub fn width_for(&self, col: FileColumn) -> f32 {
        if col.is_required() {
            return col.clamp_width(200.0);
        }
        self.columns
            .iter()
            .find(|spec| spec.id == col)
            .and_then(|spec| spec.width)
            .map(|w| col.clamp_width(w))
            .unwrap_or_else(|| col.default_width().unwrap_or(200.0))
    }

    /// Sets and clamps the width for a non-`Name` column.
    pub fn set_width(&mut self, col: FileColumn, width: f32) {
        if col.is_required() {
            return;
        }
        if !self.columns.iter().any(|spec| spec.id == col) {
            self.sanitize();
        }
        if let Some(spec) = self.columns.iter_mut().find(|spec| spec.id == col) {
            spec.width = Some(col.clamp_width(width));
        }
    }

    /// Returns `true` if `col` is visible (`Name` is always visible).
    #[must_use]
    pub fn is_visible(&self, col: FileColumn) -> bool {
        if col.is_required() {
            return true;
        }
        self.columns
            .iter()
            .find(|spec| spec.id == col)
            .is_none_or(|spec| spec.visible)
    }

    /// Toggles visibility for metadata columns (`false` for `Name`, `true` otherwise).
    pub fn toggle_visible(&mut self, col: FileColumn) -> bool {
        if col.is_required() {
            return false;
        }
        if !self.columns.iter().any(|spec| spec.id == col) {
            self.sanitize();
        }
        if let Some(spec) = self.columns.iter_mut().find(|spec| spec.id == col) {
            spec.visible = !spec.visible;
            true
        } else {
            false
        }
    }

    /// Moves a metadata column one slot to the left without crossing `Name` at index 0.
    pub fn move_left(&mut self, col: FileColumn) -> bool {
        if col.is_required() {
            return false;
        }
        if let Some(idx) = self.columns.iter().position(|spec| spec.id == col)
            && idx > 1
        {
            self.columns.swap(idx, idx - 1);
            return true;
        }
        false
    }

    /// Moves a metadata column one slot to the right without moving past the end.
    pub fn move_right(&mut self, col: FileColumn) -> bool {
        if col.is_required() {
            return false;
        }
        if let Some(idx) = self.columns.iter().position(|spec| spec.id == col)
            && idx >= 1
            && idx + 1 < self.columns.len()
        {
            self.columns.swap(idx, idx + 1);
            return true;
        }
        false
    }
}

/// Per-folder view customization overrides persisted in [`SessionState`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderViewOverride {
    pub view_mode: Option<ViewMode>,
    pub grid_size: Option<GridSize>,
    pub sort: Option<SortSpec>,
    pub group_by: Option<GroupByMode>,
    pub columns: Option<ColumnConfig>,
    pub last_used_secs: u64,
}

impl FolderViewOverride {
    /// Returns `true` when no view override fields are set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.view_mode.is_none()
            && self.grid_size.is_none()
            && self.sort.is_none()
            && self.group_by.is_none()
            && self.columns.is_none()
    }

    /// Sanitizes nested override configuration (such as [`ColumnConfig`]).
    pub fn sanitize(&mut self) {
        if let Some(columns) = &mut self.columns {
            columns.sanitize();
        }
    }
}

/// Normalizes a filesystem path into a canonical lookup key for per-folder view overrides.
#[must_use]
pub fn normalize_folder_key(path: &Path) -> String {
    let display = onyx_core::normalize_display_path(path);
    let mut normalized = display.trim().replace('/', "\\");
    while normalized.ends_with('\\') {
        if normalized.len() == 1 {
            break;
        }
        let bytes = normalized.as_bytes();
        if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            break;
        }
        normalized.pop();
    }
    #[cfg(windows)]
    {
        normalized.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        normalized
    }
}

/// Filters `groups` to known [`VALID_SIDEBAR_GROUPS`] identifiers, deduplicating in order.
#[must_use]
pub fn sanitize_collapsed_sidebar_groups(groups: Vec<String>) -> Vec<String> {
    let mut sanitized = Vec::with_capacity(groups.len());
    for group in groups {
        if VALID_SIDEBAR_GROUPS.contains(&group.as_str()) && !sanitized.contains(&group) {
            sanitized.push(group);
        }
    }
    sanitized
}

/// Persistent window and tab session state restored across restarts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionState {
    pub tabs: Vec<PathBuf>,
    pub active_tab: usize,
    pub dual_pane: bool,
    pub secondary_path: Option<PathBuf>,
    pub window_width: u32,
    pub window_height: u32,
    pub sidebar_visible: bool,
    pub sidebar_width: f32,
    pub preview_width: Option<f32>,
    pub pane_split_ratio: f32,
    #[serde(default)]
    pub split_orientation: SplitOrientation,
    pub terminal_visible: bool,
    pub terminal_height: Option<f32>,
    /// Dock side of the terminal panel; session files written before it existed load as
    /// [`TerminalDock::Bottom`].
    #[serde(default)]
    pub terminal_dock: TerminalDock,
    /// Preferred panel width for the side docks; `None` means [`DEFAULT_TERMINAL_WIDTH`].
    #[serde(default)]
    pub terminal_width: Option<f32>,
    pub collapsed_sidebar_groups: Vec<String>,
    pub preview_side: PreviewSide,
    pub col_date_width: f32,
    pub col_type_width: f32,
    pub col_size_width: f32,
    #[serde(default)]
    pub columns: ColumnConfig,
    #[serde(default)]
    pub folder_views: BTreeMap<String, FolderViewOverride>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active_tab: 0,
            dual_pane: false,
            secondary_path: None,
            window_width: 1280,
            window_height: 800,
            sidebar_visible: true,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            preview_width: None,
            pane_split_ratio: DEFAULT_PANE_SPLIT_RATIO,
            split_orientation: SplitOrientation::default(),
            terminal_visible: false,
            terminal_height: None,
            terminal_dock: TerminalDock::Bottom,
            terminal_width: None,
            collapsed_sidebar_groups: Vec::new(),
            preview_side: PreviewSide::Right,
            col_date_width: DEFAULT_COL_DATE_WIDTH,
            col_type_width: DEFAULT_COL_TYPE_WIDTH,
            col_size_width: DEFAULT_COL_SIZE_WIDTH,
            columns: ColumnConfig::default(),
            folder_views: BTreeMap::new(),
        }
    }
}

impl SessionState {
    /// Clamps and sanitizes persisted layout fields to safe bounds.
    ///
    /// The active tab index is clamped to the last existing tab (`0` when there are none) so a
    /// stale `session.json` cannot make the UI index past the end of the tab list.
    pub fn sanitize(&mut self) {
        self.active_tab = self.active_tab.min(self.tabs.len().saturating_sub(1));
        self.sidebar_width = clamp_sidebar_width(self.sidebar_width);
        self.preview_width = clamp_preview_width(self.preview_width);
        self.terminal_height = clamp_terminal_height(self.terminal_height);
        self.terminal_width = clamp_terminal_width(self.terminal_width);
        self.pane_split_ratio = clamp_pane_split_ratio(self.pane_split_ratio);
        self.col_date_width = clamp_col_date_width(self.col_date_width);
        self.col_type_width = clamp_col_type_width(self.col_type_width);
        self.col_size_width = clamp_col_size_width(self.col_size_width);

        let legacy_differs = (self.col_date_width - DEFAULT_COL_DATE_WIDTH).abs() > f32::EPSILON
            || (self.col_type_width - DEFAULT_COL_TYPE_WIDTH).abs() > f32::EPSILON
            || (self.col_size_width - DEFAULT_COL_SIZE_WIDTH).abs() > f32::EPSILON;

        if self.columns == ColumnConfig::default() && legacy_differs {
            self.columns
                .set_width(FileColumn::Modified, self.col_date_width);
            self.columns
                .set_width(FileColumn::Kind, self.col_type_width);
            self.columns
                .set_width(FileColumn::Size, self.col_size_width);
            self.columns.sanitize();
        } else {
            self.columns.sanitize();
            self.col_date_width = self.columns.width_for(FileColumn::Modified);
            self.col_type_width = self.columns.width_for(FileColumn::Kind);
            self.col_size_width = self.columns.width_for(FileColumn::Size);
        }

        self.collapsed_sidebar_groups =
            sanitize_collapsed_sidebar_groups(std::mem::take(&mut self.collapsed_sidebar_groups));

        self.folder_views.retain(|_, ov| !ov.is_empty());
        for ov in self.folder_views.values_mut() {
            ov.sanitize();
        }
        self.evict_oldest_folder_views();
    }

    /// Resets layout preferences to defaults while preserving tabs, active tab,
    /// dual-pane mode, secondary path, window dimensions, and per-folder overrides.
    pub fn reset_layout(&mut self) {
        self.sidebar_visible = true;
        self.sidebar_width = DEFAULT_SIDEBAR_WIDTH;
        self.preview_width = None;
        self.pane_split_ratio = DEFAULT_PANE_SPLIT_RATIO;
        self.collapsed_sidebar_groups.clear();
        self.preview_side = PreviewSide::Right;
        self.col_date_width = DEFAULT_COL_DATE_WIDTH;
        self.col_type_width = DEFAULT_COL_TYPE_WIDTH;
        self.col_size_width = DEFAULT_COL_SIZE_WIDTH;
        self.columns = ColumnConfig::default();
    }

    /// Returns the stored per-folder view override for `path`, if any.
    #[must_use]
    pub fn get_folder_view(&self, path: &Path) -> Option<&FolderViewOverride> {
        self.folder_views.get(&normalize_folder_key(path))
    }

    /// Stores or removes the per-folder view override for `path`, enforcing LRU capacity.
    pub fn set_folder_view(&mut self, path: &Path, mut ov: FolderViewOverride) {
        let key = normalize_folder_key(path);
        if ov.is_empty() {
            self.folder_views.remove(&key);
            return;
        }
        ov.sanitize();
        if ov.last_used_secs == 0 {
            ov.last_used_secs = current_unix_epoch_secs();
        }
        self.folder_views.insert(key, ov);
        self.evict_oldest_folder_views();
    }

    /// Removes the per-folder view override for `path`, returning `true` if one existed.
    pub fn reset_folder_view(&mut self, path: &Path) -> bool {
        self.folder_views
            .remove(&normalize_folder_key(path))
            .is_some()
    }

    fn evict_oldest_folder_views(&mut self) {
        let excess = self
            .folder_views
            .len()
            .saturating_sub(MAX_FOLDER_VIEW_OVERRIDES);
        if excess == 0 {
            return;
        }
        let mut entries: Vec<(u64, String)> = self
            .folder_views
            .iter()
            .map(|(key, ov)| (ov.last_used_secs, key.clone()))
            .collect();
        entries.sort_unstable();
        for (_, key) in entries.into_iter().take(excess) {
            self.folder_views.remove(&key);
        }
    }

    /// Returns the preferred preview width, falling back to the single- or dual-pane default.
    #[must_use]
    pub fn effective_preview_width(&self) -> f32 {
        self.preview_width.unwrap_or(if self.dual_pane {
            DEFAULT_PREVIEW_WIDTH_DUAL
        } else {
            DEFAULT_PREVIEW_WIDTH_SINGLE
        })
    }

    /// Returns `true` if the given sidebar group ID is currently collapsed.
    #[must_use]
    pub fn is_sidebar_group_collapsed(&self, group_id: &str) -> bool {
        self.collapsed_sidebar_groups
            .iter()
            .any(|id| id == group_id)
    }

    /// Sets the collapsed state for a valid sidebar group ID.
    pub fn set_sidebar_group_collapsed(&mut self, group_id: &str, collapsed: bool) {
        if !VALID_SIDEBAR_GROUPS.contains(&group_id) {
            return;
        }
        if collapsed {
            if !self.is_sidebar_group_collapsed(group_id) {
                self.collapsed_sidebar_groups.push(group_id.to_string());
            }
        } else {
            self.collapsed_sidebar_groups.retain(|id| id != group_id);
        }
    }

    /// Toggles the collapsed state for a valid sidebar group ID and returns the new state.
    pub fn toggle_sidebar_group(&mut self, group_id: &str) -> bool {
        let next = !self.is_sidebar_group_collapsed(group_id);
        self.set_sidebar_group_collapsed(group_id, next);
        self.is_sidebar_group_collapsed(group_id)
    }
}

fn current_unix_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn normalize_for_cmp(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = if raw.len() > 3 {
        raw.trim_end_matches(['\\', '/'])
    } else {
        raw.as_ref()
    };
    #[cfg(windows)]
    {
        trimmed.replace('/', "\\").to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    normalize_for_cmp(a) == normalize_for_cmp(b)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use onyx_core::{GroupByMode, SortColumn, SortDirection, SortSpec};

    #[test]
    fn normalize_folder_key_handles_verbatim_unc_roots_and_slashes() {
        #[cfg(windows)]
        {
            assert_eq!(
                normalize_folder_key(Path::new(r"\\?\C:\Users\Alice\Docs\")),
                r"c:\users\alice\docs"
            );
            assert_eq!(
                normalize_folder_key(Path::new("C:/Users/Alice/Docs/")),
                r"c:\users\alice\docs"
            );
            assert_eq!(normalize_folder_key(Path::new(r"C:\")), r"c:\");
            assert_eq!(normalize_folder_key(Path::new(r"\\?\C:\")), r"c:\");
            assert_eq!(normalize_folder_key(Path::new("C:///")), r"c:\");
            assert_eq!(
                normalize_folder_key(Path::new(r"\\?\UNC\Server\Share\Folder\")),
                r"\\server\share\folder"
            );
            assert_eq!(
                normalize_folder_key(Path::new(r"\\Server\Share\")),
                r"\\server\share"
            );
            assert_eq!(
                normalize_folder_key(Path::new("//server/share")),
                r"\\server\share"
            );
            assert_eq!(normalize_folder_key(Path::new(r"\")), r"\");
            assert_eq!(normalize_folder_key(Path::new("/")), r"\");
        }

        #[cfg(not(windows))]
        {
            assert_eq!(
                normalize_folder_key(Path::new("/home/alice/Docs/")),
                r"\home\alice\Docs"
            );
            assert_eq!(normalize_folder_key(Path::new("/")), r"\");
        }
    }

    #[test]
    fn file_column_metadata_and_column_config_operations() {
        assert_eq!(
            FileColumn::all(),
            &[
                FileColumn::Name,
                FileColumn::Modified,
                FileColumn::Kind,
                FileColumn::Size
            ]
        );
        assert!(FileColumn::Name.is_required());
        assert!(!FileColumn::Modified.is_required());
        assert_eq!(FileColumn::Name.label(), "Name");
        assert_eq!(FileColumn::Modified.label(), "Date modified");
        assert_eq!(FileColumn::Kind.label(), "Type");
        assert_eq!(FileColumn::Size.label(), "Size");
        assert_eq!(FileColumn::Name.default_width(), None);
        assert_eq!(
            FileColumn::Modified.default_width(),
            Some(DEFAULT_COL_DATE_WIDTH)
        );
        assert!((FileColumn::Name.clamp_width(999.0) - 200.0).abs() < f32::EPSILON);

        let mut cfg = ColumnConfig::default();
        assert!(cfg.is_visible(FileColumn::Name));
        assert!(!cfg.toggle_visible(FileColumn::Name));
        assert!(cfg.is_visible(FileColumn::Name));

        assert!(cfg.toggle_visible(FileColumn::Kind));
        assert!(!cfg.is_visible(FileColumn::Kind));
        assert!(cfg.toggle_visible(FileColumn::Kind));
        assert!(cfg.is_visible(FileColumn::Kind));

        // Cannot move Name or move anything into index 0 or past the end.
        assert!(!cfg.move_left(FileColumn::Name));
        assert!(!cfg.move_right(FileColumn::Name));
        assert!(!cfg.move_left(FileColumn::Modified));
        assert!(!cfg.move_right(FileColumn::Size));

        // Move Kind left past Modified -> [Name, Kind, Modified, Size].
        assert!(cfg.move_left(FileColumn::Kind));
        assert_eq!(
            cfg.columns.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![
                FileColumn::Name,
                FileColumn::Kind,
                FileColumn::Modified,
                FileColumn::Size,
            ]
        );
        // Move Kind right back -> [Name, Modified, Kind, Size].
        assert!(cfg.move_right(FileColumn::Kind));
        assert_eq!(cfg, ColumnConfig::default());

        // Set and clamp widths.
        cfg.set_width(FileColumn::Name, 500.0);
        assert!((cfg.width_for(FileColumn::Name) - 200.0).abs() < f32::EPSILON);
        cfg.set_width(FileColumn::Modified, 999.0);
        assert!((cfg.width_for(FileColumn::Modified) - MAX_COL_DATE_WIDTH).abs() < f32::EPSILON);
    }

    #[test]
    fn column_config_sanitize_dedups_anchors_name_and_fills_missing() {
        let mut cfg = ColumnConfig {
            columns: vec![
                ColumnSpec {
                    id: FileColumn::Size,
                    visible: false,
                    width: Some(999.0),
                },
                ColumnSpec {
                    id: FileColumn::Name,
                    visible: false,
                    width: Some(321.0),
                },
                ColumnSpec {
                    id: FileColumn::Size,
                    visible: true,
                    width: Some(80.0),
                },
                ColumnSpec {
                    id: FileColumn::Modified,
                    visible: true,
                    width: Some(f32::NAN),
                },
            ],
        };

        cfg.sanitize();

        assert_eq!(cfg.columns.len(), 4);
        assert_eq!(cfg.columns[0].id, FileColumn::Name);
        assert!(cfg.columns[0].visible);
        assert_eq!(cfg.columns[0].width, None);

        assert_eq!(cfg.columns[1].id, FileColumn::Size);
        assert!(!cfg.columns[1].visible);
        assert_eq!(cfg.columns[1].width, Some(MAX_COL_SIZE_WIDTH));

        assert_eq!(cfg.columns[2].id, FileColumn::Modified);
        assert!(cfg.columns[2].visible);
        assert_eq!(cfg.columns[2].width, Some(DEFAULT_COL_DATE_WIDTH));

        assert_eq!(cfg.columns[3].id, FileColumn::Kind);
        assert!(cfg.columns[3].visible);
        assert_eq!(cfg.columns[3].width, Some(DEFAULT_COL_TYPE_WIDTH));
    }

    #[test]
    fn folder_view_override_and_lru_eviction() {
        let empty = FolderViewOverride::default();
        assert!(empty.is_empty());

        let mut session = SessionState::default();
        let folder = Path::new(r"D:\Projects\Onyx");

        // Setting an empty override removes any existing entry.
        session.set_folder_view(
            folder,
            FolderViewOverride {
                view_mode: Some(ViewMode::Grid),
                grid_size: Some(GridSize::Large),
                sort: Some(SortSpec {
                    column: SortColumn::Modified,
                    direction: SortDirection::Descending,
                    folders_first: true,
                }),
                group_by: Some(GroupByMode::Kind),
                columns: None,
                last_used_secs: 0,
            },
        );
        let stored = session
            .get_folder_view(Path::new("d:/projects/onyx/"))
            .unwrap();
        assert_eq!(stored.view_mode, Some(ViewMode::Grid));
        assert!(stored.last_used_secs > 0);

        session.set_folder_view(folder, FolderViewOverride::default());
        assert!(session.get_folder_view(folder).is_none());

        // Populate MAX + 5 overrides and verify oldest timestamps are evicted.
        for idx in 0..(MAX_FOLDER_VIEW_OVERRIDES + 5) {
            let path_str = format!(r"C:\Folder_{idx:03}");
            session.set_folder_view(
                Path::new(&path_str),
                FolderViewOverride {
                    view_mode: Some(ViewMode::Details),
                    last_used_secs: (idx as u64) + 100,
                    ..FolderViewOverride::default()
                },
            );
        }
        assert_eq!(session.folder_views.len(), MAX_FOLDER_VIEW_OVERRIDES);
        for evicted in 0..5 {
            let path_str = format!(r"C:\Folder_{evicted:03}");
            assert!(session.get_folder_view(Path::new(&path_str)).is_none());
        }
        assert!(
            session
                .get_folder_view(Path::new(r"C:\Folder_005"))
                .is_some()
        );

        // reset_layout resets columns but preserves folder_views.
        session.columns.set_width(FileColumn::Modified, 220.0);
        session.reset_layout();
        assert_eq!(session.columns, ColumnConfig::default());
        assert_eq!(session.folder_views.len(), MAX_FOLDER_VIEW_OVERRIDES);
        assert!(session.reset_folder_view(Path::new(r"C:\Folder_005")));
        assert!(!session.reset_folder_view(Path::new(r"C:\Folder_005")));
    }

    #[test]
    fn terminal_height_clamps_and_defaults_for_legacy_sessions() {
        assert_eq!(clamp_terminal_height(Some(240.0)), Some(240.0));
        assert_eq!(clamp_terminal_height(Some(10.0)), Some(MIN_TERMINAL_HEIGHT));
        assert_eq!(
            clamp_terminal_height(Some(5000.0)),
            Some(MAX_TERMINAL_HEIGHT)
        );
        assert_eq!(clamp_terminal_height(Some(f32::NAN)), None);
        assert_eq!(clamp_terminal_height(Some(f32::NEG_INFINITY)), None);
        assert_eq!(clamp_terminal_height(None), None);

        // Session files written before the docked terminal panel existed still load.
        let legacy: SessionState =
            serde_json::from_str(r#"{"tabs": ["C:\\Users"], "dual_pane": true}"#).unwrap();
        assert!(!legacy.terminal_visible);
        assert_eq!(legacy.terminal_height, None);

        let mut session = SessionState {
            terminal_visible: true,
            terminal_height: Some(9_000.0),
            ..SessionState::default()
        };
        session.sanitize();
        assert!(session.terminal_visible);
        assert_eq!(session.terminal_height, Some(MAX_TERMINAL_HEIGHT));
    }

    #[test]
    fn terminal_width_clamps_and_side_docks_default_for_legacy_sessions() {
        assert_eq!(clamp_terminal_width(Some(380.0)), Some(380.0));
        assert_eq!(clamp_terminal_width(Some(10.0)), Some(MIN_TERMINAL_WIDTH));
        assert_eq!(
            clamp_terminal_width(Some(5_000.0)),
            Some(MAX_TERMINAL_WIDTH)
        );
        assert_eq!(clamp_terminal_width(Some(f32::NAN)), None);
        assert_eq!(clamp_terminal_width(Some(f32::INFINITY)), None);
        assert_eq!(clamp_terminal_width(None), None);

        // A session file written before the side docks existed loads docked at the bottom.
        let legacy: SessionState =
            serde_json::from_str(r#"{"terminal_visible": true, "terminal_height": 240.0}"#)
                .unwrap();
        assert_eq!(legacy.terminal_dock, TerminalDock::Bottom);
        assert_eq!(legacy.terminal_width, None);

        // The dock survives a round trip and non-finite widths are dropped by sanitize.
        let mut session: SessionState =
            serde_json::from_str(r#"{"terminal_dock": "left", "terminal_width": 9000.0}"#).unwrap();
        assert_eq!(session.terminal_dock, TerminalDock::Left);
        session.sanitize();
        assert_eq!(session.terminal_width, Some(MAX_TERMINAL_WIDTH));
        session.terminal_width = Some(f32::NAN);
        session.sanitize();
        assert_eq!(session.terminal_width, None);
    }

    #[test]
    fn terminal_font_size_clamps_steps_and_survives_a_legacy_config() {
        // The default is what the panel painted before the setting existed.
        assert_eq!(AppConfig::default().clamped_terminal_font_size(), 12.5);
        assert_eq!(
            AppConfig::default().clamped_terminal_font_size(),
            DEFAULT_TERMINAL_FONT_SIZE
        );

        // A hand-written file can hold anything; reads clamp instead of trusting it.
        assert_eq!(clamp_terminal_font_size(14.0), 14.0);
        assert_eq!(clamp_terminal_font_size(0.5), MIN_TERMINAL_FONT_SIZE);
        assert_eq!(clamp_terminal_font_size(1_000.0), MAX_TERMINAL_FONT_SIZE);
        assert_eq!(
            clamp_terminal_font_size(f32::NAN),
            DEFAULT_TERMINAL_FONT_SIZE
        );
        assert_eq!(
            clamp_terminal_font_size(f32::INFINITY),
            DEFAULT_TERMINAL_FONT_SIZE
        );

        // Zoom steps move by one pixel and stop at the ends of the range.
        assert_eq!(step_terminal_font_size(12.5, 1), 13.5);
        assert_eq!(step_terminal_font_size(13.5, -1), 12.5);
        assert_eq!(step_terminal_font_size(14.0, 3), 17.0);
        assert_eq!(
            step_terminal_font_size(MAX_TERMINAL_FONT_SIZE, 1),
            MAX_TERMINAL_FONT_SIZE
        );
        assert_eq!(
            step_terminal_font_size(MIN_TERMINAL_FONT_SIZE, -4),
            MIN_TERMINAL_FONT_SIZE
        );
        // A single keystroke is one step, never a jump.
        assert_eq!(
            step_terminal_font_size(DEFAULT_TERMINAL_FONT_SIZE, 1) - DEFAULT_TERMINAL_FONT_SIZE,
            TERMINAL_FONT_SIZE_STEP
        );
        assert_eq!(
            step_terminal_font_size(f32::NAN, 1),
            DEFAULT_TERMINAL_FONT_SIZE + TERMINAL_FONT_SIZE_STEP
        );

        // Config files written before the field existed load with the default size, and a
        // saved zoom level round-trips.
        let legacy: AppConfig = toml::from_str("theme = \"dark\"\n").unwrap();
        assert_eq!(legacy.terminal_font_size, DEFAULT_TERMINAL_FONT_SIZE);
        let zoomed: AppConfig = toml::from_str("terminal_font_size = 18.0\n").unwrap();
        assert_eq!(zoomed.clamped_terminal_font_size(), 18.0);
        let serialized = toml::to_string_pretty(&zoomed).unwrap();
        assert!(serialized.contains("terminal_font_size = 18.0"));
    }

    #[test]
    fn the_terminal_font_family_pairs_itself_with_the_other_face() {
        assert_eq!(
            TerminalFontFamily::default(),
            TerminalFontFamily::CascadiaMono
        );
        assert_eq!(TerminalFontFamily::ALL.len(), 2);
        for family in TerminalFontFamily::ALL {
            // Each choice falls back to the other, so the grid always gets a monospace face.
            assert_ne!(family.family(), family.fallback());
            assert_eq!(family.next().family(), family.fallback());
            assert_eq!(family.next().next(), family);
            assert_eq!(family.label(), family.family());
        }
        // A config file written before the field existed keeps Cascadia Mono, and a saved
        // choice round-trips through TOML.
        let legacy: AppConfig = toml::from_str("terminal_font_size = 14.0").unwrap();
        assert_eq!(
            legacy.terminal_font_family,
            TerminalFontFamily::CascadiaMono
        );
        let config = AppConfig {
            terminal_font_family: TerminalFontFamily::Consolas,
            ..AppConfig::default()
        };
        let serialized = toml::to_string_pretty(&config).unwrap();
        assert!(serialized.contains("terminal_font_family = \"consolas\""));
        let reloaded: AppConfig = toml::from_str(&serialized).unwrap();
        assert_eq!(reloaded.terminal_font_family, TerminalFontFamily::Consolas);
    }

    #[test]
    fn terminal_dock_labels_and_cycle_order_are_stable() {
        assert_eq!(TerminalDock::default(), TerminalDock::Bottom);
        assert_eq!(TerminalDock::Bottom.label(), "Bottom");
        assert_eq!(TerminalDock::Left.label(), "Left");
        assert_eq!(TerminalDock::Right.label(), "Right");

        let mut dock = TerminalDock::Bottom;
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(dock);
            dock = dock.next();
        }
        assert_eq!(
            seen,
            vec![
                TerminalDock::Bottom,
                TerminalDock::Left,
                TerminalDock::Right,
                TerminalDock::Bottom
            ],
            "the header button cycles bottom, left, right and back"
        );
        assert!(!TerminalDock::Bottom.is_side());
        assert!(TerminalDock::Left.is_side() && TerminalDock::Right.is_side());

        // Serde uses lowercase names so config and session files stay readable.
        assert_eq!(
            serde_json::to_string(&TerminalDock::Right).unwrap(),
            "\"right\""
        );
    }

    #[test]
    fn config_follows_the_active_folder_by_default_and_survives_legacy_files() {
        assert!(AppConfig::default().terminal_follow_folder);
        // `config.toml` written before the setting existed keeps following the folder.
        let config: AppConfig = toml::from_str("show_hidden = true").unwrap();
        assert!(config.terminal_follow_folder);
        let opted_out: AppConfig = toml::from_str("terminal_follow_folder = false").unwrap();
        assert!(!opted_out.terminal_follow_folder);
    }

    #[test]
    fn session_sanitize_clamps_active_tab_to_tab_count() {
        let mut session = SessionState {
            tabs: vec![PathBuf::from(r"C:\Users"), PathBuf::from(r"D:\Onyx")],
            active_tab: 9,
            ..SessionState::default()
        };
        session.sanitize();
        assert_eq!(session.active_tab, 1);

        // A valid index is preserved by an idempotent second pass.
        session.sanitize();
        assert_eq!(session.active_tab, 1);

        session.active_tab = 0;
        session.sanitize();
        assert_eq!(session.active_tab, 0);

        // No tabs at all collapses to the only representable index.
        let mut empty = SessionState {
            tabs: Vec::new(),
            active_tab: 3,
            ..SessionState::default()
        };
        empty.sanitize();
        assert_eq!(empty.active_tab, 0);
    }
}
