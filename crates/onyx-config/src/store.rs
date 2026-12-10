use crate::model::{AppConfig, SessionState};
use onyx_core::{OnyxError, OnyxResult};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::warn;

const CONFIG_FILE_NAME: &str = "config.toml";
const SESSION_FILE_NAME: &str = "session.json";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Manages reading and atomically persisting [`AppConfig`] and [`SessionState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigStore {
    dir: PathBuf,
}

impl ConfigStore {
    /// Returns a store backed by the platform user configuration directory (`<config_dir>/onyx`).
    #[must_use]
    pub fn default_location() -> Self {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        Self {
            dir: base.join("onyx"),
        }
    }

    /// Returns a store rooted at a custom directory (useful for isolated tests).
    #[must_use]
    pub fn with_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Returns the directory containing config and session files.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Full path to `config.toml`.
    #[must_use]
    pub fn config_path(&self) -> PathBuf {
        self.dir.join(CONFIG_FILE_NAME)
    }

    /// Full path to `session.json`.
    #[must_use]
    pub fn session_path(&self) -> PathBuf {
        self.dir.join(SESSION_FILE_NAME)
    }

    /// Loads `AppConfig` from disk, falling back to [`AppConfig::default`] if missing.
    ///
    /// An unparsable config file is quarantined to `<config.toml>.corrupt-<unix_secs>` before
    /// the defaults are returned, so the user's original file survives the next
    /// [`save_config`](Self::save_config) instead of being silently overwritten.
    #[must_use]
    pub fn load_config(&self) -> AppConfig {
        let path = self.config_path();
        let contents = match fs::read_to_string(&path) {
            Ok(data) => data,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return AppConfig::default(),
            Err(err) => {
                warn!(path = %path.display(), error = %err, "Failed to read config file; using defaults");
                return AppConfig::default();
            }
        };

        match toml::from_str::<AppConfig>(&contents) {
            Ok(cfg) => cfg,
            Err(err) => {
                log_quarantine(&path, quarantine_corrupt_file(&path), &err);
                AppConfig::default()
            }
        }
    }

    /// Atomically persists `AppConfig` as TOML.
    pub fn save_config(&self, config: &AppConfig) -> OnyxResult<()> {
        let serialized = toml::to_string_pretty(config).map_err(|err| OnyxError::Config {
            message: format!("failed to serialize AppConfig: {err}"),
        })?;
        atomic_write(&self.config_path(), serialized.as_bytes())
    }

    /// Loads `SessionState` from disk, falling back to [`SessionState::default`] if missing.
    ///
    /// Unparsable JSON is quarantined to `<session.json>.corrupt-<unix_secs>` (best effort)
    /// before defaults are returned, mirroring [`load_config`](Self::load_config).
    #[must_use]
    pub fn load_session(&self) -> SessionState {
        let path = self.session_path();
        let contents = match fs::read_to_string(&path) {
            Ok(data) => data,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return SessionState::default();
            }
            Err(err) => {
                warn!(path = %path.display(), error = %err, "Failed to read session file; using defaults");
                return SessionState::default();
            }
        };

        match serde_json::from_str::<SessionState>(&contents) {
            Ok(mut session) => {
                session.sanitize();
                session
            }
            Err(err) => {
                log_quarantine(&path, quarantine_corrupt_file(&path), &err);
                SessionState::default()
            }
        }
    }

    /// Atomically persists `SessionState` as JSON.
    pub fn save_session(&self, session: &SessionState) -> OnyxResult<()> {
        let serialized = serde_json::to_vec_pretty(session).map_err(|err| OnyxError::Config {
            message: format!("failed to serialize SessionState: {err}"),
        })?;
        atomic_write(&self.session_path(), &serialized)
    }
}

/// Atomically writes `data` to `target` by writing to `<target>.tmp.<pid>` in the same directory,
/// flushing to disk with `sync_all()`, and atomically replacing `target`.
pub fn atomic_write(target: &Path, data: &[u8]) -> OnyxResult<()> {
    if let Some(parent) = target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let pid = std::process::id();
    let (tmp_path, mut file) = loop {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = append_suffix(target, &format!(".tmp.{pid}.{sequence}"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => break (path, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };

    let write_res = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(OnyxError::Io(err));
    }

    if let Err(error) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(OnyxError::Io(error));
    }

    Ok(())
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Best-effort move of an unparsable file to `<name>.corrupt-<unix_secs>` in the same
/// directory, returning the quarantine path on success.
///
/// This never fails the load: a rename that is refused (permissions, read-only volume) is
/// logged and the caller falls back to defaults exactly as before.
fn quarantine_corrupt_file(path: &Path) -> Option<PathBuf> {
    let base = format!(".corrupt-{}", current_unix_secs());
    let mut candidate = append_suffix(path, &base);
    let mut sequence = 0u32;
    while candidate.exists() && sequence < 1_000 {
        sequence += 1;
        candidate = append_suffix(path, &format!("{base}.{sequence}"));
    }

    match fs::rename(path, &candidate) {
        Ok(()) => Some(candidate),
        Err(err) => {
            warn!(path = %path.display(), error = %err, "Failed to quarantine corrupt file");
            None
        }
    }
}

fn log_quarantine(path: &Path, quarantined: Option<PathBuf>, error: &dyn std::fmt::Display) {
    match quarantined {
        Some(backup) => warn!(
            path = %path.display(),
            quarantined = %backup.display(),
            error = %error,
            "Corrupt config or session file quarantined; falling back to defaults"
        ),
        None => warn!(
            path = %path.display(),
            error = %error,
            "Corrupt config or session file could not be quarantined; falling back to defaults"
        ),
    }
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::model::MAX_RECENT_LOCATIONS;
    use onyx_core::{FavoriteItem, ThemeMode, ViewMode};
    use tempfile::TempDir;

    #[test]
    fn config_round_trip_and_atomic_overwrite() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());

        // Missing config returns default.
        assert_eq!(store.load_config(), AppConfig::default());

        let mut cfg = AppConfig {
            theme: ThemeMode::Light,
            accent_hex: Some("#0078D4".to_string()),
            folder_icon_color: Some(onyx_core::FolderIconColor::White),
            simple_folder_icons: true,
            show_hidden: true,
            show_system: false,
            default_view: ViewMode::Grid,
            dual_pane_default: true,
            show_preview_pane: false,
            calculate_folder_sizes: false,
            default_terminal: "pwsh".to_string(),
            favorites: vec![FavoriteItem {
                name: "Projects".to_string(),
                path: PathBuf::from(r"D:\Projects"),
            }],
            excluded_index_dirs: vec![PathBuf::from(r"C:\Windows")],
            indexed_search: true,
            recent_locations: vec![PathBuf::from(r"D:\Onyx")],
            ..AppConfig::default()
        };

        store.save_config(&cfg).unwrap();
        assert_eq!(store.load_config(), cfg);

        // Overwrite existing file cleanly without leaving temp files behind.
        cfg.theme = ThemeMode::System;
        cfg.accent_hex = Some("#FF5500".to_string());
        cfg.default_terminal = "cmd".to_string();
        cfg.folder_icon_color = None;
        cfg.simple_folder_icons = false;
        store.save_config(&cfg).unwrap();
        assert_eq!(store.load_config(), cfg);

        let left_over_tmp = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains(".tmp."));
        assert!(!left_over_tmp);
    }

    #[test]
    fn corrupt_config_and_session_fallback_to_default() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());

        fs::write(store.config_path(), b"not = [valid toml").unwrap();
        assert_eq!(store.load_config(), AppConfig::default());

        fs::write(store.session_path(), b"{corrupt json").unwrap();
        assert_eq!(store.load_session(), SessionState::default());
    }

    fn files_starting_with(dir: &Path, prefix: &str) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(prefix))
            })
            .collect()
    }

    #[test]
    fn corrupt_config_is_quarantined_and_survives_the_next_save() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());
        let original = "not = [valid toml";
        fs::write(store.config_path(), original).unwrap();

        assert_eq!(store.load_config(), AppConfig::default());

        let quarantined = files_starting_with(tmp.path(), "config.toml.corrupt-");
        assert_eq!(quarantined.len(), 1);
        assert_eq!(fs::read_to_string(&quarantined[0]).unwrap(), original);
        assert!(!store.config_path().exists());

        // A repeated corrupt load must not clobber the file already moved aside.
        fs::write(store.config_path(), "still = [broken").unwrap();
        assert_eq!(store.load_config(), AppConfig::default());
        let quarantined = files_starting_with(tmp.path(), "config.toml.corrupt-");
        assert_eq!(quarantined.len(), 2);
        assert!(
            quarantined.iter().any(|path| {
                fs::read_to_string(path).is_ok_and(|contents| contents == original)
            })
        );

        // Saving defaults afterwards leaves every quarantined copy intact.
        store.save_config(&AppConfig::default()).unwrap();
        assert_eq!(store.load_config(), AppConfig::default());
        assert_eq!(
            files_starting_with(tmp.path(), "config.toml.corrupt-").len(),
            2
        );
        assert!(
            files_starting_with(tmp.path(), "config.toml.corrupt-")
                .iter()
                .any(|path| fs::read_to_string(path).is_ok_and(|contents| contents == original))
        );
    }

    #[test]
    fn corrupt_session_is_quarantined_and_survives_the_next_save() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());
        let original = "{corrupt json";
        fs::write(store.session_path(), original).unwrap();

        assert_eq!(store.load_session(), SessionState::default());

        let quarantined = files_starting_with(tmp.path(), "session.json.corrupt-");
        assert_eq!(quarantined.len(), 1);
        assert_eq!(fs::read_to_string(&quarantined[0]).unwrap(), original);
        assert!(!store.session_path().exists());

        store.save_session(&SessionState::default()).unwrap();
        assert_eq!(fs::read_to_string(&quarantined[0]).unwrap(), original);
    }

    #[test]
    fn session_with_out_of_range_active_tab_is_clamped_on_load() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());

        let json = r#"{
            "tabs": ["C:\\Users", "D:\\Onyx"],
            "active_tab": 9
        }"#;
        fs::write(store.session_path(), json).unwrap();

        let loaded = store.load_session();
        assert_eq!(loaded.tabs.len(), 2);
        assert_eq!(loaded.active_tab, 1);
    }

    #[test]
    fn session_round_trip() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());

        let session = SessionState {
            tabs: vec![PathBuf::from(r"C:\Users"), PathBuf::from(r"D:\Onyx")],
            active_tab: 1,
            dual_pane: true,
            secondary_path: Some(PathBuf::from(r"D:\Projects")),
            window_width: 1920,
            window_height: 1080,
            sidebar_visible: false,
            sidebar_width: 280.0,
            preview_width: Some(340.0),
            pane_split_ratio: 0.62,
            collapsed_sidebar_groups: vec![
                crate::model::SIDEBAR_GROUP_FAVORITES.to_string(),
                crate::model::SIDEBAR_GROUP_DRIVES.to_string(),
            ],
            preview_side: crate::model::PreviewSide::Left,
            ..SessionState::default()
        };

        store.save_session(&session).unwrap();
        assert_eq!(store.load_session(), session);
    }

    #[test]
    fn legacy_session_missing_layout_fields_uses_defaults() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());

        let legacy_json = r#"{
            "tabs": ["C:\\Users", "D:\\Onyx"],
            "active_tab": 1,
            "dual_pane": true,
            "secondary_path": "D:\\Projects",
            "window_width": 1600,
            "window_height": 900
        }"#;
        fs::write(store.session_path(), legacy_json).unwrap();

        let loaded = store.load_session();
        assert_eq!(
            loaded.tabs,
            vec![PathBuf::from(r"C:\Users"), PathBuf::from(r"D:\Onyx")]
        );
        assert_eq!(loaded.active_tab, 1);
        assert!(loaded.dual_pane);
        assert_eq!(loaded.secondary_path, Some(PathBuf::from(r"D:\Projects")));
        assert_eq!(loaded.window_width, 1600);
        assert_eq!(loaded.window_height, 900);
        assert!(loaded.sidebar_visible);
        assert_eq!(loaded.sidebar_width, crate::model::DEFAULT_SIDEBAR_WIDTH);
        assert_eq!(loaded.preview_width, None);
        assert_eq!(
            loaded.effective_preview_width(),
            crate::model::DEFAULT_PREVIEW_WIDTH_DUAL
        );
        assert_eq!(
            loaded.pane_split_ratio,
            crate::model::DEFAULT_PANE_SPLIT_RATIO
        );
        assert!(loaded.collapsed_sidebar_groups.is_empty());
        assert_eq!(loaded.preview_side, crate::model::PreviewSide::Right);
    }

    #[test]
    fn session_load_clamps_and_sanitizes_layout_values() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());

        let out_of_bounds_json = r#"{
            "tabs": ["C:\\Users"],
            "active_tab": 0,
            "dual_pane": false,
            "secondary_path": null,
            "window_width": 1280,
            "window_height": 800,
            "sidebar_visible": false,
            "sidebar_width": 999.0,
            "preview_width": 50.0,
            "pane_split_ratio": 0.99,
            "collapsed_sidebar_groups": ["favorites", "unknown_group", "favorites", "drives"],
            "preview_side": "left"
        }"#;
        fs::write(store.session_path(), out_of_bounds_json).unwrap();

        let loaded = store.load_session();
        assert!(!loaded.sidebar_visible);
        assert_eq!(loaded.sidebar_width, crate::model::MAX_SIDEBAR_WIDTH);
        assert_eq!(loaded.preview_width, Some(crate::model::MIN_PREVIEW_WIDTH));
        assert_eq!(loaded.pane_split_ratio, crate::model::MAX_PANE_SPLIT_RATIO);
        assert_eq!(
            loaded.collapsed_sidebar_groups,
            vec!["favorites".to_string(), "drives".to_string()]
        );
        assert_eq!(loaded.preview_side, crate::model::PreviewSide::Left);

        let mut non_finite = SessionState {
            sidebar_width: f32::NAN,
            preview_width: Some(f32::INFINITY),
            pane_split_ratio: f32::NEG_INFINITY,
            ..SessionState::default()
        };
        non_finite.sanitize();
        assert_eq!(
            non_finite.sidebar_width,
            crate::model::DEFAULT_SIDEBAR_WIDTH
        );
        assert_eq!(non_finite.preview_width, None);
        assert_eq!(
            non_finite.effective_preview_width(),
            crate::model::DEFAULT_PREVIEW_WIDTH_SINGLE
        );
        assert_eq!(
            non_finite.pane_split_ratio,
            crate::model::DEFAULT_PANE_SPLIT_RATIO
        );
    }

    #[test]
    fn session_reset_layout_preserves_tabs_and_paths() {
        let mut session = SessionState {
            tabs: vec![PathBuf::from(r"C:\Users"), PathBuf::from(r"D:\Onyx")],
            active_tab: 1,
            dual_pane: true,
            secondary_path: Some(PathBuf::from(r"D:\Projects")),
            window_width: 1440,
            window_height: 900,
            sidebar_visible: false,
            sidebar_width: 350.0,
            preview_width: Some(420.0),
            pane_split_ratio: 0.7,
            collapsed_sidebar_groups: vec!["quick_access".to_string()],
            preview_side: crate::model::PreviewSide::Left,
            ..SessionState::default()
        };

        session.reset_layout();

        assert_eq!(
            session.tabs,
            vec![PathBuf::from(r"C:\Users"), PathBuf::from(r"D:\Onyx")]
        );
        assert_eq!(session.active_tab, 1);
        assert!(session.dual_pane);
        assert_eq!(session.secondary_path, Some(PathBuf::from(r"D:\Projects")));
        assert_eq!(session.window_width, 1440);
        assert_eq!(session.window_height, 900);
        assert!(session.sidebar_visible);
        assert_eq!(session.sidebar_width, crate::model::DEFAULT_SIDEBAR_WIDTH);
        assert_eq!(session.preview_width, None);
        assert_eq!(
            session.pane_split_ratio,
            crate::model::DEFAULT_PANE_SPLIT_RATIO
        );
        assert!(session.collapsed_sidebar_groups.is_empty());
        assert_eq!(session.preview_side, crate::model::PreviewSide::Right);
    }

    #[test]
    fn favorites_and_recent_helpers() {
        let mut cfg = AppConfig::default();

        cfg.add_favorite(FavoriteItem {
            name: "Docs".to_string(),
            path: PathBuf::from(r"C:\Docs"),
        });
        cfg.add_favorite(FavoriteItem {
            name: "Documents".to_string(),
            path: PathBuf::from(r"c:\docs\"),
        });
        assert_eq!(cfg.favorites.len(), 1);
        assert_eq!(cfg.favorites[0].name, "Documents");

        assert!(cfg.remove_favorite(Path::new(r"C:\Docs")));
        assert!(!cfg.remove_favorite(Path::new(r"C:\Docs")));
        assert!(cfg.favorites.is_empty());

        for i in 0..25 {
            cfg.record_recent(PathBuf::from(format!(r"C:\Dir{i}")));
        }
        assert_eq!(cfg.recent_locations.len(), MAX_RECENT_LOCATIONS);
        assert_eq!(cfg.recent_locations[0], PathBuf::from(r"C:\Dir24"));

        // Recording an already-present location moves it to the front without growing length.
        cfg.record_recent(PathBuf::from(r"C:\Dir10"));
        assert_eq!(cfg.recent_locations.len(), MAX_RECENT_LOCATIONS);
        assert_eq!(cfg.recent_locations[0], PathBuf::from(r"C:\Dir10"));
    }

    #[test]
    fn legacy_config_without_default_terminal_loads_with_default_wt() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());

        let legacy_toml = r#"
theme = "Dark"
show_hidden = true
show_system = false
default_view = "Grid"
dual_pane_default = false
show_preview_pane = true
excluded_index_dirs = ['C:\Windows']
"#;
        fs::write(store.config_path(), legacy_toml).unwrap();

        let loaded = store.load_config();
        assert_eq!(loaded.default_terminal, "wt");
        assert_eq!(loaded.normalized_terminal(), "wt");
        assert!(loaded.show_hidden);
        assert!(loaded.calculate_folder_sizes);
        assert!(!loaded.keep_running_in_background);
        assert!(!loaded.launch_at_startup);
        assert_eq!(loaded.default_view, ViewMode::Grid);
        assert_eq!(
            loaded.excluded_index_dirs,
            vec![PathBuf::from(r"C:\Windows")]
        );
    }

    #[test]
    fn background_and_startup_flags_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());
        let cfg = AppConfig {
            keep_running_in_background: true,
            launch_at_startup: true,
            ..AppConfig::default()
        };
        store.save_config(&cfg).unwrap();
        let loaded = store.load_config();
        assert!(loaded.keep_running_in_background);
        assert!(loaded.launch_at_startup);
    }

    #[test]
    fn folder_size_mode_roundtrips_and_honors_legacy_bool() {
        use crate::FolderSizeMode;
        let tmp = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(tmp.path().to_path_buf());

        let legacy_off = AppConfig {
            calculate_folder_sizes: false,
            folder_size_mode: None,
            ..AppConfig::default()
        };
        assert_eq!(legacy_off.effective_folder_size_mode(), FolderSizeMode::Off);

        let mut on_demand = AppConfig::default();
        on_demand.set_folder_size_mode(FolderSizeMode::OnDemand);
        assert!(on_demand.calculate_folder_sizes);
        store.save_config(&on_demand).unwrap();

        let loaded = store.load_config();
        assert_eq!(
            loaded.effective_folder_size_mode(),
            FolderSizeMode::OnDemand
        );
    }

    #[test]
    fn default_terminal_and_excluded_dir_helpers() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.default_terminal, "wt");
        assert_eq!(cfg.normalized_terminal(), "wt");

        cfg.set_default_terminal("pwsh");
        assert_eq!(cfg.default_terminal, "pwsh");
        assert_eq!(cfg.normalized_terminal(), "pwsh");

        cfg.set_default_terminal("cmd");
        assert_eq!(cfg.default_terminal, "cmd");
        assert_eq!(cfg.normalized_terminal(), "cmd");

        cfg.set_default_terminal("unknown-shell");
        assert_eq!(cfg.default_terminal, "wt");

        assert!(cfg.add_excluded_index_dir(PathBuf::from(r"C:\Temp")));
        assert!(!cfg.add_excluded_index_dir(PathBuf::from(r"c:\temp\")));
        assert!(!cfg.add_excluded_index_dir(PathBuf::new()));
        assert_eq!(cfg.excluded_index_dirs.len(), 1);

        assert!(cfg.remove_excluded_index_dir(Path::new(r"C:\Temp")));
        assert!(!cfg.remove_excluded_index_dir(Path::new(r"C:\Temp")));
        assert!(cfg.excluded_index_dirs.is_empty());
    }

    #[test]
    fn cloud_and_linux_sidebar_groups_toggle_and_persist_independently() {
        let dir = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(dir.path().to_path_buf());
        let mut session = SessionState::default();

        assert!(session.toggle_sidebar_group(crate::model::SIDEBAR_GROUP_CLOUD));
        assert!(!session.is_sidebar_group_collapsed(crate::model::SIDEBAR_GROUP_DRIVES));
        assert!(!session.is_sidebar_group_collapsed(crate::model::SIDEBAR_GROUP_LINUX));

        assert!(session.toggle_sidebar_group(crate::model::SIDEBAR_GROUP_LINUX));
        store.save_session(&session).unwrap();

        let reloaded = store.load_session();
        assert!(reloaded.is_sidebar_group_collapsed(crate::model::SIDEBAR_GROUP_CLOUD));
        assert!(reloaded.is_sidebar_group_collapsed(crate::model::SIDEBAR_GROUP_LINUX));
        assert!(!reloaded.is_sidebar_group_collapsed(crate::model::SIDEBAR_GROUP_DRIVES));
    }

    #[test]
    fn umbra_theme_grid_size_and_column_widths_roundtrip_cleanly() {
        let dir = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(dir.path().to_path_buf());
        let cfg = AppConfig {
            theme: onyx_core::ThemeMode::Umbra,
            grid_size: onyx_core::GridSize::Large,
            ..AppConfig::default()
        };
        store.save_config(&cfg).unwrap();
        let loaded = store.load_config();
        assert_eq!(loaded.theme, onyx_core::ThemeMode::Umbra);
        assert_eq!(loaded.grid_size, onyx_core::GridSize::Large);

        let custom_cfg = AppConfig {
            ui_density: crate::model::UiDensity::Compact,
            custom_theme: Some("nord-night".to_string()),
            workspace_presets: vec![crate::model::WorkspacePreset {
                name: "Review".to_string(),
                dual_pane: true,
                split_orientation: crate::model::SplitOrientation::Horizontal,
                split_ratio: 0.45,
                sidebar_visible: false,
                preview_visible: true,
                preview_side: crate::model::PreviewSide::Left,
                primary_path: Some(PathBuf::from(r"D:\Projects\Onyx")),
                secondary_path: Some(PathBuf::from(
                    "sftp://deploy@build.example.com:2222/srv/releases",
                )),
            }],
            remote_connections: vec![crate::model::RemoteConnectionProfile {
                name: "Build Box".to_string(),
                protocol: "sftp".to_string(),
                host: "build.example.com".to_string(),
                port: 2222,
                username: "deploy".to_string(),
                initial_path: "/srv/releases".to_string(),
                key_path: Some(r"C:\Users\me\.ssh\id_ed25519".to_string()),
            }],
            ..cfg
        };
        store.save_config(&custom_cfg).unwrap();
        let custom_loaded = store.load_config();
        assert_eq!(custom_loaded.ui_density, crate::model::UiDensity::Compact);
        assert_eq!(custom_loaded.custom_theme.as_deref(), Some("nord-night"));
        assert_eq!(custom_loaded.workspace_presets.len(), 1);
        assert_eq!(
            custom_loaded.workspace_presets[0].primary_path.as_deref(),
            Some(Path::new(r"D:\Projects\Onyx"))
        );
        assert_eq!(
            custom_loaded.workspace_presets[0].secondary_path.as_deref(),
            Some(Path::new(
                "sftp://deploy@build.example.com:2222/srv/releases"
            ))
        );
        assert_eq!(custom_loaded.workspace_presets.len(), 1);
        assert_eq!(custom_loaded.remote_connections.len(), 1);
        assert_eq!(
            custom_loaded.remote_connections[0]
                .to_virtual_path()
                .unwrap()
                .to_uri_string(),
            "sftp://deploy@build.example.com:2222/srv/releases"
        );
        assert_eq!(
            custom_loaded.workspace_presets[0].split_orientation,
            crate::model::SplitOrientation::Horizontal
        );

        let sess = SessionState {
            split_orientation: crate::model::SplitOrientation::Horizontal,
            ..SessionState::default()
        };
        store.save_session(&sess).unwrap();
        assert_eq!(
            store.load_session().split_orientation,
            crate::model::SplitOrientation::Horizontal
        );

        // Legacy removed theme names in existing config files fall back gracefully to Dark.
        let legacy_path = dir.path().join("config.toml");
        std::fs::write(&legacy_path, "theme = \"Orbit\"\n").unwrap();
        assert_eq!(store.load_config().theme, onyx_core::ThemeMode::Dark);

        // Session column widths are sanitized and roundtrip cleanly.
        let session = SessionState {
            col_date_width: 188.0,
            col_type_width: 152.0,
            col_size_width: 110.0,
            ..SessionState::default()
        };
        store.save_session(&session).unwrap();
        let reloaded_session = store.load_session();
        assert!((reloaded_session.col_date_width - 188.0).abs() < 0.01);
        assert!((reloaded_session.col_type_width - 152.0).abs() < 0.01);
        assert!((reloaded_session.col_size_width - 110.0).abs() < 0.01);
        assert!(
            (reloaded_session
                .columns
                .width_for(crate::model::FileColumn::Modified)
                - 188.0)
                .abs()
                < 0.01
        );
    }

    #[test]
    fn legacy_session_column_widths_and_folder_views_roundtrip() {
        let dir = TempDir::new().unwrap();
        let store = ConfigStore::with_dir(dir.path().to_path_buf());

        let legacy_json = r#"{
            "tabs": ["D:\\Onyx"],
            "active_tab": 0,
            "col_date_width": 204.0,
            "col_type_width": 164.0,
            "col_size_width": 118.0,
            "collapsed_sidebar_groups": ["network", "favorites"]
        }"#;
        fs::write(store.session_path(), legacy_json).unwrap();

        let mut loaded = store.load_session();
        assert!(
            (loaded.columns.width_for(crate::model::FileColumn::Modified) - 204.0).abs() < 0.01
        );
        assert!((loaded.columns.width_for(crate::model::FileColumn::Kind) - 164.0).abs() < 0.01);
        assert!((loaded.columns.width_for(crate::model::FileColumn::Size) - 118.0).abs() < 0.01);
        assert!(loaded.is_sidebar_group_collapsed(crate::model::SIDEBAR_GROUP_NETWORK));

        // Modify columns and add a folder view override, then save and reload.
        assert!(
            loaded
                .columns
                .toggle_visible(crate::model::FileColumn::Size)
        );
        assert!(loaded.columns.move_left(crate::model::FileColumn::Kind));
        loaded
            .columns
            .set_width(crate::model::FileColumn::Modified, 232.0);
        loaded.set_folder_view(
            Path::new(r"\\?\D:\Onyx\Docs\"),
            crate::model::FolderViewOverride {
                view_mode: Some(ViewMode::Grid),
                grid_size: Some(onyx_core::GridSize::Large),
                sort: Some(onyx_core::SortSpec {
                    column: onyx_core::SortColumn::Size,
                    direction: onyx_core::SortDirection::Descending,
                    folders_first: false,
                }),
                group_by: Some(onyx_core::GroupByMode::ModifiedDate),
                columns: Some(loaded.columns.clone()),
                last_used_secs: 42,
            },
        );
        store.save_session(&loaded).unwrap();

        let reloaded = store.load_session();
        assert_eq!(reloaded.columns, loaded.columns);
        assert!((reloaded.col_date_width - 232.0).abs() < 0.01);
        let ov = reloaded.get_folder_view(Path::new("d:/onyx/docs")).unwrap();
        assert_eq!(ov.view_mode, Some(ViewMode::Grid));
        assert_eq!(ov.grid_size, Some(onyx_core::GridSize::Large));
        assert_eq!(ov.group_by, Some(onyx_core::GroupByMode::ModifiedDate));
        assert_eq!(ov.columns.as_ref(), Some(&loaded.columns));
        assert_eq!(ov.last_used_secs, 42);
    }
}
