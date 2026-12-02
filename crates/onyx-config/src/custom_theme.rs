//! User-defined `.toml` theme discovery, validation, and sample creation.

use crate::store::atomic_write;
use onyx_core::OnyxResult;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Subdirectory inside the Onyx config directory holding user `.toml` theme files.
pub const THEMES_DIR_NAME: &str = "themes";
/// Default filename generated when creating a sample custom theme.
pub const SAMPLE_THEME_FILE: &str = "nord-night.toml";

const fn default_dark() -> bool {
    true
}

/// Deserializable TOML specification for a custom color theme.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomThemeSpec {
    pub name: String,
    #[serde(default = "default_dark")]
    pub is_dark: bool,
    pub bg_base: Option<String>,
    pub bg_chrome: Option<String>,
    pub bg_sidebar: Option<String>,
    pub bg_surface: Option<String>,
    pub bg_surface_alt: Option<String>,
    pub bg_elevated: Option<String>,
    pub bg_hover: Option<String>,
    pub text_primary: Option<String>,
    pub text_secondary: Option<String>,
    pub text_muted: Option<String>,
    pub border_subtle: Option<String>,
    pub accent: Option<String>,
}

/// Parsed 24-bit RGB color overrides so UI theme structs remain `Copy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResolvedCustomColors {
    pub is_dark: bool,
    pub bg_base: Option<u32>,
    pub bg_chrome: Option<u32>,
    pub bg_sidebar: Option<u32>,
    pub bg_surface: Option<u32>,
    pub bg_surface_alt: Option<u32>,
    pub bg_elevated: Option<u32>,
    pub bg_hover: Option<u32>,
    pub text_primary: Option<u32>,
    pub text_secondary: Option<u32>,
    pub text_muted: Option<u32>,
    pub border_subtle: Option<u32>,
    pub accent: Option<u32>,
}

/// Discovered custom `.toml` theme ready for selection in Settings and startup bootstrap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomThemeEntry {
    pub id: String,
    pub name: String,
    pub colors: ResolvedCustomColors,
    pub path: PathBuf,
}

/// Parses `#RRGGBB` or `RRGGBB` hex strings into a 24-bit RGB integer.
#[must_use]
pub fn parse_hex_rgb(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// Returns the custom themes directory (`<config_dir>/themes`).
#[must_use]
pub fn themes_dir_for(config_dir: &Path) -> PathBuf {
    config_dir.join(THEMES_DIR_NAME)
}

fn resolve_opt_hex(val: Option<&str>) -> Option<u32> {
    val.and_then(parse_hex_rgb)
}

fn parse_theme_file(path: &Path) -> Option<CustomThemeEntry> {
    let stem = path.file_stem()?.to_str()?.trim();
    if stem.is_empty() {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let spec: CustomThemeSpec = toml::from_str(&raw).ok()?;
    let name = spec.name.trim();
    let display_name = if name.is_empty() {
        stem.to_string()
    } else {
        name.to_string()
    };

    Some(CustomThemeEntry {
        id: stem.to_ascii_lowercase(),
        name: display_name,
        colors: ResolvedCustomColors {
            is_dark: spec.is_dark,
            bg_base: resolve_opt_hex(spec.bg_base.as_deref()),
            bg_chrome: resolve_opt_hex(spec.bg_chrome.as_deref()),
            bg_sidebar: resolve_opt_hex(spec.bg_sidebar.as_deref()),
            bg_surface: resolve_opt_hex(spec.bg_surface.as_deref()),
            bg_surface_alt: resolve_opt_hex(spec.bg_surface_alt.as_deref()),
            bg_elevated: resolve_opt_hex(spec.bg_elevated.as_deref()),
            bg_hover: resolve_opt_hex(spec.bg_hover.as_deref()),
            text_primary: resolve_opt_hex(spec.text_primary.as_deref()),
            text_secondary: resolve_opt_hex(spec.text_secondary.as_deref()),
            text_muted: resolve_opt_hex(spec.text_muted.as_deref()),
            border_subtle: resolve_opt_hex(spec.border_subtle.as_deref()),
            accent: resolve_opt_hex(spec.accent.as_deref()),
        },
        path: path.to_path_buf(),
    })
}

/// Scans `themes_dir` for valid `*.toml` theme files, sorted case-insensitively by name.
#[must_use]
pub fn discover_custom_themes(themes_dir: &Path) -> Vec<CustomThemeEntry> {
    let Ok(read_dir) = fs::read_dir(themes_dir) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for item in read_dir.flatten() {
        let path = item.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"))
            && let Some(parsed) = parse_theme_file(&path)
        {
            entries.push(parsed);
        }
    }
    entries.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    entries
}

/// Loads one custom theme matching `id` (file stem, case-insensitive) from `themes_dir`.
#[must_use]
pub fn load_custom_theme(themes_dir: &Path, id: &str) -> Option<CustomThemeEntry> {
    let target = id.trim().to_ascii_lowercase();
    if target.is_empty() {
        return None;
    }
    discover_custom_themes(themes_dir)
        .into_iter()
        .find(|entry| entry.id == target)
}

/// Writes the curated `"Nord Night"` sample `.toml` theme inside `themes_dir` if absent.
pub fn write_sample_custom_theme(themes_dir: &Path) -> OnyxResult<PathBuf> {
    let path = themes_dir.join(SAMPLE_THEME_FILE);
    if path.exists() {
        return Ok(path);
    }
    let sample = CustomThemeSpec {
        name: "Nord Night".to_string(),
        is_dark: true,
        bg_base: Some("#1E222A".to_string()),
        bg_chrome: Some("#242933".to_string()),
        bg_sidebar: Some("#20252E".to_string()),
        bg_surface: Some("#282E3A".to_string()),
        bg_surface_alt: Some("#232833".to_string()),
        bg_elevated: Some("#2E3440".to_string()),
        bg_hover: Some("#3B4252".to_string()),
        text_primary: Some("#ECEFF4".to_string()),
        text_secondary: Some("#D8DEE9".to_string()),
        text_muted: Some("#8F9BB3".to_string()),
        border_subtle: Some("#3B4252".to_string()),
        accent: Some("#88C0D0".to_string()),
    };
    let serialized = toml::to_string_pretty(&sample).unwrap_or_default();
    atomic_write(&path, serialized.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn sample_theme_discover_and_load_roundtrips_cleanly() {
        let dir = TempDir::new().unwrap();
        let themes_dir = themes_dir_for(dir.path());
        let sample_path = write_sample_custom_theme(&themes_dir).unwrap();
        assert!(sample_path.exists());

        let discovered = discover_custom_themes(&themes_dir);
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].id, "nord-night");
        assert_eq!(discovered[0].name, "Nord Night");
        assert_eq!(discovered[0].colors.bg_base, Some(0x1E222A));
        assert_eq!(discovered[0].colors.accent, Some(0x88C0D0));

        let loaded = load_custom_theme(&themes_dir, "NORD-NIGHT").unwrap();
        assert_eq!(loaded, discovered[0]);
    }

    #[test]
    fn malformed_toml_and_invalid_hex_values_do_not_break_discovery() {
        let dir = TempDir::new().unwrap();
        let themes_dir = themes_dir_for(dir.path());
        fs::create_dir_all(&themes_dir).unwrap();
        fs::write(themes_dir.join("broken.toml"), "this is = [not toml").unwrap();
        fs::write(
            themes_dir.join("partial.toml"),
            "name = \"Slate\"\nis_dark = true\nbg_base = \"not-hex\"\naccent = \"#4ADE80\"\n",
        )
        .unwrap();

        let discovered = discover_custom_themes(&themes_dir);
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].id, "partial");
        assert_eq!(discovered[0].colors.bg_base, None);
        assert_eq!(discovered[0].colors.accent, Some(0x4ADE80));
    }
}
