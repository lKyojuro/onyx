//! Persistent atomic configuration and session recovery for Onyx.

mod custom_theme;
mod keybindings;
mod model;
mod store;

pub use custom_theme::{
    CustomThemeEntry, CustomThemeSpec, ResolvedCustomColors, SAMPLE_THEME_FILE, THEMES_DIR_NAME,
    discover_custom_themes, load_custom_theme, parse_hex_rgb, themes_dir_for,
    write_sample_custom_theme,
};
pub use keybindings::{
    DEFAULT_KEYBINDINGS, KeyBindingsConfig, KeyChord, KeyMatch, KeySequence, is_modifier_key_name,
};
pub use model::{
    AppConfig, ColumnConfig, ColumnSpec, CustomFolderApp, DEFAULT_COL_DATE_WIDTH,
    DEFAULT_COL_SIZE_WIDTH, DEFAULT_COL_TYPE_WIDTH, DEFAULT_PANE_SPLIT_RATIO,
    DEFAULT_PREVIEW_WIDTH_DUAL, DEFAULT_PREVIEW_WIDTH_SINGLE, DEFAULT_SIDEBAR_WIDTH,
    DEFAULT_TERMINAL, DEFAULT_TERMINAL_FONT_SIZE, DEFAULT_TERMINAL_HEIGHT, DEFAULT_TERMINAL_WIDTH,
    FileColumn, FolderSizeMode, FolderViewOverride, MAX_COL_DATE_WIDTH, MAX_COL_SIZE_WIDTH,
    MAX_COL_TYPE_WIDTH, MAX_FOLDER_VIEW_OVERRIDES, MAX_PANE_SPLIT_RATIO, MAX_PREVIEW_WIDTH,
    MAX_RECENT_LOCATIONS, MAX_SIDEBAR_WIDTH, MAX_TERMINAL_FONT_SIZE, MAX_TERMINAL_HEIGHT,
    MAX_TERMINAL_WIDTH, MIN_COL_DATE_WIDTH, MIN_COL_SIZE_WIDTH, MIN_COL_TYPE_WIDTH,
    MIN_PANE_SPLIT_RATIO, MIN_PREVIEW_WIDTH, MIN_SIDEBAR_WIDTH, MIN_TERMINAL_FONT_SIZE,
    MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH, PreviewSide, RemoteConnectionProfile,
    SIDEBAR_GROUP_CLOUD, SIDEBAR_GROUP_DRIVES, SIDEBAR_GROUP_FAVORITES, SIDEBAR_GROUP_LINUX,
    SIDEBAR_GROUP_NETWORK, SIDEBAR_GROUP_QUICK_ACCESS, SIDEBAR_GROUP_REMOTE, SIDEBAR_GROUP_TAGS,
    SUPPORTED_TERMINALS, SessionState, SplitOrientation, TERMINAL_FONT_SIZE_STEP, TerminalDock,
    TerminalFontFamily, UiDensity, VALID_SIDEBAR_GROUPS, WorkspacePreset, clamp_col_date_width,
    clamp_col_size_width, clamp_col_type_width, clamp_pane_split_ratio, clamp_preview_width,
    clamp_sidebar_width, clamp_terminal_font_size, clamp_terminal_height, clamp_terminal_width,
    normalize_folder_key, sanitize_collapsed_sidebar_groups, step_terminal_font_size,
};
pub use store::{ConfigStore, atomic_write};
