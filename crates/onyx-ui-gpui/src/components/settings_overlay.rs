//! Settings overlay (`Ctrl+,`) matching `SettingsOverlayModal` in
//! `crates/onyx-ui/ui/components/settings_overlay.slint`: appearance, browsing
//! behavior, tooling and search-indexing rows that apply immediately and
//! persist atomically through `ConfigStore`.

use crate::components::a11y;
use crate::components::tooltip::with_tooltip;
use crate::components::{ActionButtonProps, fluent_action_button, fluent_chip, vertical_divider};
use crate::explorer::OnyxExplorer;
use crate::icons::{OnyxGlyph, render_file_folder_svg, render_glyph};
use crate::theme::{
    ACCENT_PRESETS, CELESTIAL_THEMES, FONT_LG, FONT_SM, FONT_XS, OnyxTheme, RADIUS_LG, RADIUS_MD,
    RADIUS_SM,
};
use gpui_kit::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Role, StatefulInteractiveElement, Styled, Window, deferred, div, linear_color_stop,
    linear_gradient, px, rgb,
};
use onyx_config::{FolderSizeMode, SplitOrientation, TerminalFontFamily, UiDensity};
use onyx_core::{FolderIconColor, GridSize, ThemeMode, ViewMode};
use std::path::{Path, PathBuf};

const CARD_WIDTH: f32 = 960.0;
const CARD_HEIGHT: f32 = 720.0;
const SIDEBAR_WIDTH: f32 = 196.0;
const SETTINGS_LAYER: usize = 24;

/// Active category tab in the Settings dialog sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Appearance,
    Browsing,
    Search,
    Shortcuts,
    System,
}

impl SettingsTab {
    pub const ALL: [Self; 5] = [
        Self::Appearance,
        Self::Browsing,
        Self::Search,
        Self::Shortcuts,
        Self::System,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Appearance => "Appearance",
            Self::Browsing => "Browsing",
            Self::Search => "Search",
            Self::Shortcuts => "Shortcuts",
            Self::System => "System",
        }
    }

    #[must_use]
    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::Appearance => "Theme, accent color, density, and default view layout.",
            Self::Browsing => "Visibility, split panes, workspace presets, and folder sizes.",
            Self::Search => "Background FTS5/USN indexing and excluded folders.",
            Self::Shortcuts => "Customize single hotkeys and 2-key chord sequences.",
            Self::System => "Terminal profile, background tray, startup, and shell defaults.",
        }
    }

    #[must_use]
    pub const fn glyph(self) -> OnyxGlyph {
        match self {
            Self::Appearance => OnyxGlyph::Sun,
            Self::Browsing => OnyxGlyph::Folder,
            Self::Search => OnyxGlyph::Search,
            Self::Shortcuts => OnyxGlyph::Command,
            Self::System => OnyxGlyph::Settings,
        }
    }
}
/// Number of excluded index folders rendered before the list is elided.
pub const MAX_VISIBLE_EXCLUDED_DIRS: usize = 3;

/// Terminal profiles offered by the settings overlay, in display order.
pub const TERMINAL_CHOICES: [(&str, &str); 3] = [
    ("wt", "Windows Terminal"),
    ("pwsh", "PowerShell"),
    ("cmd", "Command Prompt"),
];

/// Returns the terminal profile id that follows `current` in [`TERMINAL_CHOICES`].
#[must_use]
pub fn next_terminal(current: &str) -> &'static str {
    let normalized = match current.trim().to_ascii_lowercase().as_str() {
        "pwsh" | "powershell" => "pwsh",
        "cmd" | "command-prompt" => "cmd",
        _ => "wt",
    };
    let index = TERMINAL_CHOICES
        .iter()
        .position(|(id, _)| *id == normalized)
        .unwrap_or(0);
    let next = (index + 1) % TERMINAL_CHOICES.len();
    TERMINAL_CHOICES.get(next).map_or("wt", |(id, _)| *id)
}

/// Maps a [`ThemeMode`] onto the palette's dark-mode flag. `System` resolves via
/// the Windows app theme.
#[must_use]
pub fn resolve_dark_mode(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Dark | ThemeMode::Oled | ThemeMode::Umbra => true,
        ThemeMode::Light => false,
        ThemeMode::System => onyx_windows::detect_system_theme() == ThemeMode::Dark,
    }
}

/// Maps a [`ThemeMode`] onto the palette's pure-black OLED flag.
#[must_use]
pub const fn resolve_oled_mode(mode: ThemeMode) -> bool {
    matches!(mode, ThemeMode::Oled)
}

/// Short label of a theme mode for the segmented control.
#[must_use]
pub const fn theme_label(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::Dark => "Dark",
        ThemeMode::Oled => "OLED",
        ThemeMode::Light => "Light",
        ThemeMode::System => "System",
        ThemeMode::Umbra => "Umbra",
    }
}

/// Short label of the On/Off switch chips.
#[must_use]
pub const fn toggle_label(on: bool) -> &'static str {
    if on { "On" } else { "Off" }
}

/// Display labels of the excluded index folders, elided to
/// [`MAX_VISIBLE_EXCLUDED_DIRS`] entries.
#[must_use]
pub fn excluded_dir_labels(dirs: &[PathBuf]) -> Vec<String> {
    dirs.iter()
        .take(MAX_VISIBLE_EXCLUDED_DIRS)
        .map(|path| path.display().to_string())
        .collect()
}

/// Count of excluded directories hidden by [`MAX_VISIBLE_EXCLUDED_DIRS`].
#[must_use]
pub fn hidden_excluded_count(dirs: &[PathBuf]) -> usize {
    dirs.len().saturating_sub(MAX_VISIBLE_EXCLUDED_DIRS)
}

/// The view mode that the "Default view" control offers next to `current`.
#[must_use]
pub const fn view_label(mode: ViewMode) -> &'static str {
    match mode {
        ViewMode::Grid => "Grid",
        ViewMode::Details | ViewMode::List => "Details",
    }
}

fn settings_row(
    title: &str,
    description: &str,
    theme: OnyxTheme,
    controls: Vec<AnyElement>,
) -> impl IntoElement {
    let mut value_group = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(px(6.0));
    for control in controls {
        value_group = value_group.child(control);
    }

    div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(px(12.0))
        .w_full()
        .min_h(px(44.0))
        .px(px(14.0))
        .py(px(8.0))
        .rounded(RADIUS_MD)
        .border_1()
        .border_color(theme.border_subtle())
        .bg(theme.bg_surface_alt())
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(FONT_SM)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_primary())
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_size(FONT_XS)
                        .text_color(theme.text_muted())
                        .child(description.to_string()),
                ),
        )
        .child(value_group)
}

/// Renders the deferred settings overlay when open.
pub fn render_settings_overlay(
    view: &OnyxExplorer,
    window: &Window,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    if !view.settings_open {
        return None;
    }
    let theme = view.theme;
    let config = &view.config;
    let theme_mode = config.theme;
    let default_view = config.default_view;
    let show_hidden = config.show_hidden;
    let show_system = config.show_system;
    let preview_visible = view.preview_visible;
    let dual_pane_default = config.dual_pane_default;
    let folder_size_mode = view.folder_size_mode;
    let terminal = config.normalized_terminal().to_string();
    let excluded_labels = excluded_dir_labels(&config.excluded_index_dirs);
    let hidden_excluded = hidden_excluded_count(&config.excluded_index_dirs);
    let excluded_count = config.excluded_index_dirs.len();

    // Reading order: the header acts first, then every control row top to bottom.
    let ring = &view.modals.settings;
    ring.begin();
    let esc_focus = ring.slot();
    let close_focus = ring.slot();

    let mut theme_controls: Vec<AnyElement> = [
        ThemeMode::Dark,
        ThemeMode::Oled,
        ThemeMode::Light,
        ThemeMode::System,
    ]
    .into_iter()
    .map(|mode| {
        let handle = ring.slot();
        fluent_chip(
            format!("settings-theme-{}", theme_label(mode)).into(),
            theme_label(mode),
            theme_mode == mode,
            true,
            theme,
            Some(Box::new(cx.listener(move |explorer, _, window, cx| {
                explorer.set_theme_mode(mode, window, cx);
            }))),
        )
        .role(Role::RadioButton)
        .aria_label(format!("Theme: {}", theme_label(mode)))
        .aria_selected(theme_mode == mode)
        .track_focus(&handle)
        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
        .into_any_element()
    })
    .collect();

    if let Some(umbra) = CELESTIAL_THEMES.first().copied() {
        let handle = ring.slot();
        let is_active = theme_mode == umbra.mode;
        let mode = umbra.mode;
        let swatch = div()
            .w(px(14.0))
            .h(px(14.0))
            .rounded_full()
            .border_1()
            .border_color(if theme.dark_mode {
                gpui_kit::rgba(0xffffff2e)
            } else {
                gpui_kit::rgba(0x00000024)
            })
            .bg(linear_gradient(
                135.0,
                linear_color_stop(rgb(umbra.preview_from), 0.0),
                linear_color_stop(rgb(umbra.preview_to), 1.0),
            ));
        theme_controls.push(
            with_tooltip(
                div()
                    .id("settings-theme-Umbra")
                    .role(Role::RadioButton)
                    .aria_label("Theme: Umbra")
                    .aria_selected(is_active)
                    .track_focus(&handle)
                    .focus_visible(move |style| a11y::focus_ring_style(theme, style))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .h(px(28.0))
                    .px(px(10.0))
                    .rounded(RADIUS_SM)
                    .border_1()
                    .border_color(if is_active {
                        theme.accent_bright()
                    } else {
                        theme.border_subtle()
                    })
                    .bg(if is_active {
                        theme.bg_selected()
                    } else {
                        theme.bg_surface()
                    })
                    .cursor_pointer()
                    .hover(move |s| {
                        if !is_active {
                            s.bg(theme.bg_hover()).border_color(theme.border_strong())
                        } else {
                            s
                        }
                    })
                    .on_click(cx.listener(move |explorer, _, window, cx| {
                        explorer.set_theme_mode(mode, window, cx);
                    }))
                    .child(swatch)
                    .child(
                        div()
                            .text_size(FONT_XS)
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_active {
                                theme.text_primary()
                            } else {
                                theme.text_secondary()
                            })
                            .child(umbra.name),
                    ),
                umbra.tagline,
                None,
                theme,
            )
            .into_any_element(),
        );
    }

    let mut accent_controls: Vec<AnyElement> = Vec::with_capacity(ACCENT_PRESETS.len());
    let sys_handle = ring.slot();
    let is_system_accent = config.accent_hex.is_none();
    accent_controls.push(
        fluent_chip(
            "settings-accent-system".into(),
            "System",
            is_system_accent,
            true,
            theme,
            Some(Box::new(cx.listener(|explorer, _, _, cx| {
                explorer.set_accent_hex(None, cx);
            }))),
        )
        .role(Role::RadioButton)
        .aria_label("Accent color: System")
        .aria_selected(is_system_accent)
        .track_focus(&sys_handle)
        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
        .into_any_element(),
    );

    for preset in ACCENT_PRESETS {
        let Some(preset_hex) = preset.hex else {
            continue;
        };
        let handle = ring.slot();
        let is_active = config
            .accent_hex
            .as_deref()
            .is_some_and(|cur| cur.eq_ignore_ascii_case(preset_hex));
        let swatch_color = gpui_kit::rgb(preset.preview_rgb);
        accent_controls.push(
            div()
                .id(format!("settings-accent-{}", preset.name))
                .role(Role::RadioButton)
                .aria_label(format!("Accent color: {}", preset.name))
                .aria_selected(is_active)
                .track_focus(&handle)
                .focus_visible(move |style| a11y::focus_ring_style(theme, style))
                .flex()
                .items_center()
                .justify_center()
                .w(px(22.0))
                .h(px(22.0))
                .rounded_full()
                .border_2()
                .border_color(if is_active {
                    theme.text_primary()
                } else {
                    theme.border_subtle()
                })
                .cursor_pointer()
                .hover(move |s| s.border_color(theme.text_secondary()))
                .on_click(cx.listener(move |explorer, _, _, cx| {
                    explorer.set_accent_hex(Some(preset_hex.to_string()), cx);
                }))
                .child(
                    div()
                        .w(px(14.0))
                        .h(px(14.0))
                        .rounded_full()
                        .bg(swatch_color),
                )
                .into_any_element(),
        );
    }

    let mut folder_color_controls: Vec<AnyElement> = FolderIconColor::ALL
        .into_iter()
        .map(|color| {
            let handle = ring.slot();
            let is_active = theme.resolved_folder_icon_color() == color;
            let swatch_color: gpui_kit::Hsla = gpui_kit::rgb(color.preview_rgb()).into();
            div()
                .id(format!("settings-folder-color-{}", color.label()))
                .role(Role::RadioButton)
                .aria_label(format!("Folder color: {}", color.label()))
                .aria_selected(is_active)
                .track_focus(&handle)
                .focus_visible(move |s| a11y::focus_ring_style(theme, s))
                .flex()
                .items_center()
                .justify_center()
                .w(px(22.0))
                .h(px(22.0))
                .rounded_full()
                .cursor_pointer()
                .border_2()
                .border_color(if is_active {
                    theme.text_primary()
                } else {
                    gpui_kit::transparent_black()
                })
                .hover(move |s| {
                    if !is_active {
                        s.border_color(theme.border_strong())
                    } else {
                        s
                    }
                })
                .on_click(cx.listener(move |explorer, _, _, cx| {
                    explorer.set_folder_icon_color(color, cx);
                }))
                .child(
                    div()
                        .w(px(14.0))
                        .h(px(14.0))
                        .rounded_full()
                        .border_1()
                        .border_color(theme.border_subtle())
                        .bg(swatch_color),
                )
                .into_any_element()
        })
        .collect();

    // Live mini preview showing Empty + Full folder side by side in the chosen color & design.
    folder_color_controls.push(
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .ml(px(6.0))
            .px(px(6.0))
            .h(px(26.0))
            .rounded(RADIUS_SM)
            .bg(theme.bg_input())
            .border_1()
            .border_color(theme.border_subtle())
            .child(render_file_folder_svg(theme, false, px(18.0)))
            .child(render_file_folder_svg(theme, true, px(18.0)))
            .into_any_element(),
    );

    let folder_design_controls: Vec<AnyElement> = [(false, "Detailed"), (true, "Simple")]
        .into_iter()
        .map(|(simple, label)| {
            let handle = ring.slot();
            let is_active = config.simple_folder_icons == simple;
            fluent_chip(
                format!("settings-folder-design-{label}").into(),
                label,
                is_active,
                true,
                theme,
                Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                    explorer.set_simple_folder_icons(simple, cx);
                }))),
            )
            .role(Role::RadioButton)
            .aria_label(format!("Folder design: {label}"))
            .aria_selected(is_active)
            .track_focus(&handle)
            .focus_visible(move |s| a11y::focus_ring_style(theme, s))
            .into_any_element()
        })
        .collect();

    let grid_size = view.config.grid_size;
    let grid_size_controls: Vec<AnyElement> = GridSize::ALL
        .into_iter()
        .map(|size| {
            let handle = ring.slot();
            let is_active = grid_size == size;
            fluent_chip(
                format!("settings-grid-size-{}", size.short_label()).into(),
                size.label(),
                is_active,
                true,
                theme,
                Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                    explorer.set_default_grid_size(size, cx);
                }))),
            )
            .role(Role::RadioButton)
            .aria_label(format!("Grid icon size: {}", size.label()))
            .aria_selected(is_active)
            .track_focus(&handle)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style))
            .into_any_element()
        })
        .collect();

    let density_controls: Vec<AnyElement> = UiDensity::ALL
        .into_iter()
        .map(|density| {
            let handle = ring.slot();
            let is_active = config.ui_density == density;
            fluent_chip(
                format!("settings-density-{}", density.label()).into(),
                density.label(),
                is_active,
                true,
                theme,
                Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                    explorer.set_ui_density(density, cx);
                }))),
            )
            .role(Role::RadioButton)
            .aria_label(format!("Row density: {}", density.label()))
            .aria_selected(is_active)
            .track_focus(&handle)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style))
            .into_any_element()
        })
        .collect();

    let active_custom = config.custom_theme.as_deref();
    let mut custom_theme_controls: Vec<AnyElement> = vec![
        fluent_chip(
            "settings-custom-theme-builtin".into(),
            "Built-in",
            active_custom.is_none(),
            true,
            theme,
            Some(Box::new(cx.listener(|explorer, _, window, cx| {
                explorer.set_custom_theme(None, window, cx);
            }))),
        )
        .into_any_element(),
    ];
    for entry in &view.custom_themes {
        let id = entry.id.clone();
        let is_active = active_custom.is_some_and(|cur| cur.eq_ignore_ascii_case(&id));
        custom_theme_controls.push(
            fluent_chip(
                format!("settings-custom-theme-{id}").into(),
                &entry.name,
                is_active,
                true,
                theme,
                Some(Box::new(cx.listener(move |explorer, _, window, cx| {
                    explorer.set_custom_theme(Some(id.clone()), window, cx);
                }))),
            )
            .into_any_element(),
        );
    }
    custom_theme_controls.push(
        fluent_chip(
            "settings-custom-theme-sample".into(),
            "Sample .toml",
            false,
            true,
            theme,
            Some(Box::new(cx.listener(|explorer, _, window, cx| {
                explorer.create_sample_theme_and_open(window, cx);
            }))),
        )
        .into_any_element(),
    );

    let view_controls: Vec<AnyElement> = [ViewMode::Details, ViewMode::Grid]
        .into_iter()
        .map(|mode| {
            let handle = ring.slot();
            let is_active = matches!(
                (default_view, mode),
                (ViewMode::Grid, ViewMode::Grid)
                    | (ViewMode::Details | ViewMode::List, ViewMode::Details)
            );
            fluent_chip(
                format!("settings-view-{}", view_label(mode)).into(),
                view_label(mode),
                is_active,
                true,
                theme,
                Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                    explorer.set_default_view(mode, cx);
                }))),
            )
            .role(Role::RadioButton)
            .aria_label(format!("Default view: {}", view_label(mode)))
            .aria_selected(is_active)
            .track_focus(&handle)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style))
            .into_any_element()
        })
        .collect();

    let boolean_controls = |id: &'static str,
                            title: &'static str,
                            on: bool,
                            set: fn(&mut OnyxExplorer, bool, &mut Context<OnyxExplorer>)|
     -> Vec<AnyElement> {
        [false, true]
            .into_iter()
            .map(|value| {
                let handle = ring.slot();
                fluent_chip(
                    format!("{id}-{}", toggle_label(value)).into(),
                    toggle_label(value),
                    on == value,
                    true,
                    theme,
                    Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                        set(explorer, value, cx);
                    }))),
                )
                .role(Role::CheckBox)
                .aria_label(format!("{title}: {}", toggle_label(value)))
                .track_focus(&handle)
                .focus_visible(move |style| a11y::focus_ring_style(theme, style))
                .into_any_element()
            })
            .collect()
    };

    // Tab order follows the reading order, so the boolean rows claim their
    // focus stops before the terminal and exclusion controls are built.
    let hidden_controls = boolean_controls(
        "settings-hidden",
        "Hidden files",
        show_hidden,
        OnyxExplorer::set_show_hidden,
    );
    let system_controls = boolean_controls(
        "settings-system",
        "Protected system files",
        show_system,
        OnyxExplorer::set_show_system,
    );
    let preview_controls = boolean_controls(
        "settings-preview",
        "Preview pane",
        preview_visible,
        OnyxExplorer::set_preview_visible,
    );
    let dual_controls = boolean_controls(
        "settings-dual",
        "Dual pane by default",
        dual_pane_default,
        OnyxExplorer::set_dual_pane_default,
    );
    let size_controls: Vec<AnyElement> = FolderSizeMode::ALL
        .iter()
        .map(|&mode| {
            let handle = ring.slot();
            fluent_chip(
                format!(
                    "settings-sizes-{}",
                    mode.label().to_ascii_lowercase().replace(' ', "-")
                )
                .into(),
                mode.label(),
                folder_size_mode == mode,
                true,
                theme,
                Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                    explorer.set_folder_size_mode(mode, cx);
                }))),
            )
            .role(Role::RadioButton)
            .aria_label(format!("Folder size calculation: {}", mode.label()))
            .aria_selected(folder_size_mode == mode)
            .track_focus(&handle)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style))
            .into_any_element()
        })
        .collect();

    let terminal_controls: Vec<AnyElement> = TERMINAL_CHOICES
        .iter()
        .map(|(id, label)| {
            let profile = *id;
            let handle = ring.slot();
            fluent_chip(
                format!("settings-terminal-{profile}").into(),
                label,
                terminal == profile,
                true,
                theme,
                Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                    explorer.set_default_terminal(profile, cx);
                }))),
            )
            .role(Role::RadioButton)
            .aria_label(format!("Default terminal: {label}"))
            .aria_selected(terminal == profile)
            .track_focus(&handle)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style))
            .into_any_element()
        })
        .collect();

    let terminal_next_focus = ring.slot();
    let terminal_cycle_controls: Vec<AnyElement> = vec![
        fluent_action_button(
            ActionButtonProps {
                id: "settings-terminal-next".into(),
                glyph: None,
                trailing_glyph: Some(OnyxGlyph::ChevronRight),
                label: Some("Next"),
                active: false,
                primary: false,
                danger: false,
                enabled: true,
                compact: true,
                min_width: px(28.0),
            },
            theme,
            cx.listener(|explorer, _, _, cx| {
                let next = next_terminal(explorer.config.normalized_terminal());
                explorer.set_default_terminal(next, cx);
            }),
        )
        .aria_label("Next terminal profile")
        .track_focus(&terminal_next_focus)
        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
        .into_any_element(),
    ];

    let default_explorer_controls = boolean_controls(
        "settings-default-explorer",
        "Default file manager",
        view.is_default_file_manager,
        OnyxExplorer::set_default_file_manager,
    );
    let win_e_intercept_controls = boolean_controls(
        "settings-win-e-intercept",
        "Intercept Win+E",
        view.is_win_e_intercept_enabled,
        OnyxExplorer::set_win_e_intercept,
    );
    let rollback_focus = ring.slot();
    let rollback_controls = vec![
        fluent_action_button(
            ActionButtonProps {
                id: "settings-explorer-rollback".into(),
                glyph: Some(OnyxGlyph::Undo),
                trailing_glyph: None,
                label: Some("Restore Windows Explorer defaults"),
                active: false,
                primary: false,
                danger: view.is_default_file_manager || view.is_win_e_intercept_enabled,
                enabled: view.is_default_file_manager || view.is_win_e_intercept_enabled,
                compact: true,
                min_width: px(190.0),
            },
            theme,
            cx.listener(|explorer, _, _, cx| explorer.restore_windows_explorer_defaults(cx)),
        )
        .aria_label("Restore Windows Explorer defaults")
        .track_focus(&rollback_focus)
        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
        .into_any_element(),
    ];
    let keep_background_controls = boolean_controls(
        "settings-keep-background",
        "Keep running in background",
        config.keep_running_in_background,
        OnyxExplorer::set_keep_running_in_background,
    );
    let launch_startup_controls = boolean_controls(
        "settings-launch-startup",
        "Launch at startup",
        view.launch_at_startup,
        OnyxExplorer::set_launch_at_startup,
    );
    let indexed_search_controls = boolean_controls(
        "settings-indexed-search",
        "Indexed search",
        view.indexed_search,
        OnyxExplorer::set_indexed_search,
    );
    let verify_transfers_controls = boolean_controls(
        "settings-verify-transfers",
        "Verify transfers",
        config.verify_transfers,
        OnyxExplorer::set_verify_transfers,
    );
    let terminal_follow_controls = boolean_controls(
        "settings-terminal-follow",
        "Terminal follows the folder",
        config.terminal_follow_folder,
        OnyxExplorer::set_terminal_follow_folder,
    );

    // The monospace face the grid shapes with; the advance width differs between the two, so
    // the panel re-measures its cell when this changes.
    let font_family_controls: Vec<AnyElement> = TerminalFontFamily::ALL
        .iter()
        .map(|&family| {
            let handle = ring.slot();
            let active = config.terminal_font_family == family;
            fluent_chip(
                format!(
                    "settings-terminal-font-{}",
                    family.label().to_ascii_lowercase().replace(' ', "-")
                )
                .into(),
                family.label(),
                active,
                true,
                theme,
                Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                    explorer.set_terminal_font_family(family, cx);
                }))),
            )
            .role(Role::RadioButton)
            .aria_label(format!("Terminal font: {}", family.label()))
            .aria_selected(active)
            .track_focus(&handle)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style))
            .into_any_element()
        })
        .collect();

    // Terminal text size: the same two zoom steps the panel's Ctrl+plus / Ctrl+minus take,
    // plus the reset entry that Ctrl+0 runs.
    let terminal_font_size = config.clamped_terminal_font_size();
    let font_smaller_focus = ring.slot();
    let font_larger_focus = ring.slot();
    let font_reset_focus = ring.slot();
    let terminal_font_controls: Vec<AnyElement> = vec![
        fluent_action_button(
            ActionButtonProps {
                id: "settings-terminal-font-smaller".into(),
                glyph: Some(OnyxGlyph::Minus),
                trailing_glyph: None,
                label: None,
                active: false,
                primary: false,
                danger: false,
                enabled: terminal_font_size > onyx_config::MIN_TERMINAL_FONT_SIZE,
                compact: true,
                min_width: px(28.0),
            },
            theme,
            cx.listener(|explorer, _, _, cx| explorer.zoom_terminal_font(-1, cx)),
        )
        .aria_label("Make the terminal font smaller")
        .track_focus(&font_smaller_focus)
        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
        .into_any_element(),
        div()
            .flex_shrink_0()
            .min_w(px(52.0))
            .text_size(FONT_XS)
            .text_color(theme.text_secondary())
            .child(format!("{terminal_font_size} px"))
            .into_any_element(),
        fluent_action_button(
            ActionButtonProps {
                id: "settings-terminal-font-larger".into(),
                glyph: Some(OnyxGlyph::Plus),
                trailing_glyph: None,
                label: None,
                active: false,
                primary: false,
                danger: false,
                enabled: terminal_font_size < onyx_config::MAX_TERMINAL_FONT_SIZE,
                compact: true,
                min_width: px(28.0),
            },
            theme,
            cx.listener(|explorer, _, _, cx| explorer.zoom_terminal_font(1, cx)),
        )
        .aria_label("Make the terminal font larger")
        .track_focus(&font_larger_focus)
        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
        .into_any_element(),
        fluent_action_button(
            ActionButtonProps {
                id: "settings-terminal-font-reset".into(),
                glyph: None,
                trailing_glyph: None,
                label: Some("Reset"),
                active: false,
                primary: false,
                danger: false,
                enabled: (terminal_font_size - onyx_config::DEFAULT_TERMINAL_FONT_SIZE).abs()
                    > f32::EPSILON,
                compact: true,
                min_width: px(58.0),
            },
            theme,
            cx.listener(|explorer, _, _, cx| explorer.reset_terminal_font_size(cx)),
        )
        .aria_label("Reset the terminal font size to the default")
        .track_focus(&font_reset_focus)
        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
        .into_any_element(),
    ];

    let add_excluded_focus = ring.slot();
    let mut excluded_controls: Vec<AnyElement> = vec![
        fluent_action_button(
            ActionButtonProps {
                id: "settings-add-excluded".into(),
                glyph: Some(OnyxGlyph::Plus),
                trailing_glyph: None,
                label: Some("Add current folder"),
                active: false,
                primary: false,
                danger: false,
                enabled: true,
                compact: true,
                min_width: px(28.0),
            },
            theme,
            cx.listener(|explorer, _, _, cx| {
                let path = explorer.active_directory();
                explorer.add_excluded_index_dir(path, cx);
            }),
        )
        .aria_label("Add the current folder to the excluded index folders")
        .track_focus(&add_excluded_focus)
        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
        .into_any_element(),
    ];
    if excluded_count > 0 {
        let clear_excluded_focus = ring.slot();
        excluded_controls.push(
            fluent_action_button(
                ActionButtonProps {
                    id: "settings-clear-excluded".into(),
                    glyph: None,
                    trailing_glyph: None,
                    label: Some("Clear"),
                    active: false,
                    primary: false,
                    danger: true,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.clear_excluded_index_dirs(cx)),
            )
            .aria_label("Clear all excluded index folders")
            .track_focus(&clear_excluded_focus)
            .focus_visible(move |style| a11y::focus_ring_style(theme, style))
            .into_any_element(),
        );
    }

    let active_tab = view.settings_tab;

    let mut body = div()
        .id("settings-body")
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(px(18.0))
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .pb(px(6.0))
                .border_b_1()
                .border_color(theme.border_subtle())
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(FONT_LG)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary())
                        .child(active_tab.label()),
                )
                .child(
                    div()
                        .text_size(FONT_XS)
                        .text_color(theme.text_muted())
                        .child(active_tab.subtitle()),
                ),
        );

    match active_tab {
        SettingsTab::Appearance => {
            body = body
                .child(settings_row(
                    "Theme",
                    "Choose Dark, OLED, Light, Umbra, or follow the Windows app theme.",
                    theme,
                    theme_controls,
                ))
                .child(settings_row(
                    "Accent color",
                    "Follow Windows accent or pick a highlight color.",
                    theme,
                    accent_controls,
                ))
                .child(settings_row(
                    "Folder color",
                    "Change the color of file-list folders (empty and full preview on the right).",
                    theme,
                    folder_color_controls,
                ))
                .child(settings_row(
                    "Folder design",
                    "Choose Detailed (gradient & sheets) or Simple (flat minimal) folders — both show empty and full states.",
                    theme,
                    folder_design_controls,
                ))
                .child(settings_row(
                    "Custom theme (.toml)",
                    "Load user color palettes from <config_dir>/themes/*.toml.",
                    theme,
                    custom_theme_controls,
                ))
                .child(settings_row(
                    "Default view",
                    "Layout used when a folder opens.",
                    theme,
                    view_controls,
                ))
                .child(settings_row(
                    "Grid icon size",
                    "Adjust folder and thumbnail size in Grid view (or Ctrl + Wheel).",
                    theme,
                    grid_size_controls,
                ))
                .child(settings_row(
                    "Row density",
                    "Control vertical row height and spacing in Details view.",
                    theme,
                    density_controls,
                ));
        }
        SettingsTab::Browsing => {
            let mut preset_controls: Vec<AnyElement> = vec![
                fluent_chip(
                    "settings-preset-focus".into(),
                    "Focus",
                    !view.dual_pane && !view.preview_visible,
                    true,
                    theme,
                    Some(Box::new(cx.listener(|explorer, _, _, cx| {
                        explorer.apply_builtin_layout_preset("focus", cx);
                    }))),
                )
                .into_any_element(),
                fluent_chip(
                    "settings-preset-dual-v".into(),
                    "Dual V",
                    view.dual_pane && view.split_orientation == SplitOrientation::Vertical,
                    true,
                    theme,
                    Some(Box::new(cx.listener(|explorer, _, _, cx| {
                        explorer.apply_builtin_layout_preset("dual-vertical", cx);
                    }))),
                )
                .into_any_element(),
                fluent_chip(
                    "settings-preset-dual-h".into(),
                    "Dual H",
                    view.dual_pane && view.split_orientation == SplitOrientation::Horizontal,
                    true,
                    theme,
                    Some(Box::new(cx.listener(|explorer, _, _, cx| {
                        explorer.apply_builtin_layout_preset("dual-horizontal", cx);
                    }))),
                )
                .into_any_element(),
                fluent_chip(
                    "settings-preset-inspector".into(),
                    "Inspector",
                    !view.dual_pane && view.preview_visible && view.sidebar_visible,
                    true,
                    theme,
                    Some(Box::new(cx.listener(|explorer, _, _, cx| {
                        explorer.apply_builtin_layout_preset("inspector", cx);
                    }))),
                )
                .into_any_element(),
                fluent_chip(
                    "settings-preset-save".into(),
                    "+ Save Current",
                    false,
                    true,
                    theme,
                    Some(Box::new(cx.listener(|explorer, _, _, cx| {
                        explorer.save_current_layout_preset(cx);
                    }))),
                )
                .into_any_element(),
            ];
            for (idx, preset) in view.config.workspace_presets.iter().enumerate() {
                preset_controls.push(
                    fluent_chip(
                        format!("settings-saved-preset-{idx}").into(),
                        &preset.name,
                        false,
                        true,
                        theme,
                        Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                            explorer.apply_saved_layout_preset(idx, cx);
                        }))),
                    )
                    .into_any_element(),
                );
                preset_controls.push(
                    fluent_chip(
                        format!("settings-del-preset-{idx}").into(),
                        "×",
                        false,
                        true,
                        theme,
                        Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                            explorer.delete_saved_layout_preset(idx, cx);
                        }))),
                    )
                    .into_any_element(),
                );
            }

            body = body
                .child(settings_row(
                    "Hidden files",
                    "Show files and folders marked hidden.",
                    theme,
                    hidden_controls,
                ))
                .child(settings_row(
                    "Protected system files",
                    "Also list protected operating-system files.",
                    theme,
                    system_controls,
                ))
                .child(settings_row(
                    "Preview pane",
                    "Dock the preview beside the file panes.",
                    theme,
                    preview_controls,
                ))
                .child(settings_row(
                    "Dual pane by default",
                    "Start every window with two file panes.",
                    theme,
                    dual_controls,
                ))
                .child(settings_row(
                    "Split orientation",
                    "Arrange dual panes side-by-side (Vertical) or top/bottom (Horizontal).",
                    theme,
                    vec![
                        fluent_chip(
                            "settings-split-vertical".into(),
                            "Vertical",
                            view.split_orientation == SplitOrientation::Vertical,
                            true,
                            theme,
                            Some(Box::new(cx.listener(|explorer, _, _, cx| {
                                explorer.set_split_orientation(SplitOrientation::Vertical, cx);
                            }))),
                        )
                        .into_any_element(),
                        fluent_chip(
                            "settings-split-horizontal".into(),
                            "Horizontal",
                            view.split_orientation == SplitOrientation::Horizontal,
                            true,
                            theme,
                            Some(Box::new(cx.listener(|explorer, _, _, cx| {
                                explorer.set_split_orientation(SplitOrientation::Horizontal, cx);
                            }))),
                        )
                        .into_any_element(),
                    ],
                ))
                .child(settings_row(
                    "Workspace layouts",
                    "Switch panel layouts or save the active arrangement.",
                    theme,
                    preset_controls,
                ))
                .child(settings_row(
                    "Folder sizes",
                    "Auto scans folders automatically; On Demand uses cache until requested.",
                    theme,
                    size_controls,
                ))
                .child(settings_row(
                    "Verify transfers (byte-for-byte)",
                    "Compare copied files byte-for-byte against their source and reject corrupted writes.",
                    theme,
                    verify_transfers_controls,
                ))
                .child(settings_row(
                    "Terminal follows the folder",
                    "Follow folder changes in the tab where the shell started, while it is idle and unfocused.",
                    theme,
                    terminal_follow_controls,
                ));
        }
        SettingsTab::Search => {
            body = body
                .child(settings_row(
                    "Indexed search",
                    "Keep a persistent index in the folder tree and search beyond the open folder.",
                    theme,
                    indexed_search_controls,
                ))
                .child(settings_row(
                    "Excluded index folders",
                    "Folders the background indexer must skip.",
                    theme,
                    excluded_controls,
                ))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(FONT_XS)
                        .text_color(theme.text_muted())
                        .child(view.index_status.label()),
                );

            if !excluded_labels.is_empty() {
                let mut list = div()
                    .id("settings-excluded-list")
                    .role(Role::List)
                    .aria_label("Excluded index folders")
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .w_full()
                    .gap(px(4.0))
                    .pl(px(4.0));
                for label in excluded_labels {
                    let remove_focus = ring.slot();
                    list = list.child(
                        div()
                            .id(format!("settings-excluded-{label}"))
                            .role(Role::ListItem)
                            .aria_label(format!("Excluded folder {label}"))
                            .flex()
                            .flex_row()
                            .items_center()
                            .flex_shrink_0()
                            .gap(px(6.0))
                            .w_full()
                            .h(px(22.0))
                            .px(px(6.0))
                            .rounded(RADIUS_SM)
                            .bg(theme.bg_input())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(FONT_XS)
                                    .text_color(theme.text_secondary())
                                    .child(label.clone()),
                            )
                            .child(
                                div()
                                    .id(format!("settings-remove-excluded-{label}"))
                                    .role(Role::Button)
                                    .aria_label(format!("Remove excluded folder {label}"))
                                    .track_focus(&remove_focus)
                                    .focus_visible(move |style| {
                                        a11y::focus_ring_style(theme, style)
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .rounded(RADIUS_SM)
                                    .cursor_pointer()
                                    .hover(move |style| style.bg(theme.danger_bg()))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |explorer, _, _, cx| {
                                            explorer
                                                .remove_excluded_index_dir(Path::new(&label), cx);
                                        }),
                                    )
                                    .child(render_glyph(
                                        OnyxGlyph::Close,
                                        px(10.0),
                                        theme.text_muted(),
                                    )),
                            ),
                    );
                }
                if hidden_excluded > 0 {
                    list = list.child(
                        div()
                            .text_size(FONT_XS)
                            .text_color(theme.text_muted())
                            .child(format!("+{hidden_excluded} more")),
                    );
                }
                body = body.child(list);
            }
        }
        SettingsTab::Shortcuts => {
            let shortcut_items: &[(&str, &str, &str)] = &[
                (
                    "toggle-flatten",
                    "Flattened subfolder view",
                    "Flatten subdirectories into one searchable list",
                ),
                (
                    "batch-rename",
                    "Batch rename",
                    "Open multi-file batch rename modal",
                ),
                ("dual", "Dual pane split", "Toggle side-by-side file panes"),
                (
                    "sidebar",
                    "Toggle sidebar",
                    "Show or hide the navigation sidebar",
                ),
                (
                    "preview",
                    "Toggle preview pane",
                    "Show or hide the inspector panel",
                ),
                (
                    "go-home",
                    "Go Home",
                    "2-key chord or shortcut to Home folder",
                ),
                (
                    "go-downloads",
                    "Go Downloads",
                    "2-key chord or shortcut to Downloads",
                ),
                (
                    "go-desktop",
                    "Go Desktop",
                    "2-key chord or shortcut to Desktop",
                ),
                (
                    "go-documents",
                    "Go Documents",
                    "2-key chord or shortcut to Documents",
                ),
                (
                    "go-top",
                    "Jump to top",
                    "Select the first entry in the active pane",
                ),
                (
                    "go-bottom",
                    "Jump to bottom",
                    "Select the last entry in the active pane",
                ),
            ];

            for (cmd_id, label, desc) in shortcut_items {
                let cmd_id_str = (*cmd_id).to_string();
                let is_capturing = view.capturing_hotkey_for.as_deref() == Some(*cmd_id);
                let has_override = view.config.keybindings.overrides.contains_key(*cmd_id);
                let key_label = if is_capturing {
                    "Press key… (Esc cancel)".to_string()
                } else {
                    view.config
                        .keybindings
                        .effective_label(cmd_id)
                        .unwrap_or_else(|| "Unbound".to_string())
                };
                let rebind_focus = ring.slot();
                let cmd_for_capture = cmd_id_str.clone();
                let mut row_controls: Vec<AnyElement> = vec![
                    fluent_chip(
                        format!("settings-hotkey-{cmd_id}").into(),
                        &key_label,
                        is_capturing,
                        true,
                        theme,
                        Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                            explorer.start_hotkey_capture(cmd_for_capture.clone(), cx);
                        }))),
                    )
                    .aria_label(format!("Rebind {label} shortcut"))
                    .track_focus(&rebind_focus)
                    .focus_visible(move |style| a11y::focus_ring_style(theme, style))
                    .into_any_element(),
                ];
                if has_override {
                    let cmd_for_reset = cmd_id_str;
                    row_controls.push(
                        fluent_chip(
                            format!("settings-hotkey-reset-{cmd_id}").into(),
                            "Reset",
                            false,
                            true,
                            theme,
                            Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                                explorer.reset_single_hotkey(&cmd_for_reset, cx);
                            }))),
                        )
                        .into_any_element(),
                    );
                }
                body = body.child(settings_row(label, desc, theme, row_controls));
            }

            if !view.config.keybindings.overrides.is_empty() {
                let reset_all_focus = ring.slot();
                body = body.child(settings_row(
                    "Reset custom shortcuts",
                    "Restore all keyboard shortcuts and chord sequences to defaults.",
                    theme,
                    vec![
                        fluent_action_button(
                            ActionButtonProps {
                                id: "settings-hotkey-reset-all".into(),
                                glyph: None,
                                trailing_glyph: None,
                                label: Some("Reset Defaults"),
                                active: false,
                                primary: false,
                                danger: true,
                                enabled: true,
                                compact: true,
                                min_width: px(96.0),
                            },
                            theme,
                            cx.listener(|explorer, _, _, cx| explorer.reset_all_hotkeys(cx)),
                        )
                        .track_focus(&reset_all_focus)
                        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
                        .into_any_element(),
                    ],
                ));
            }
        }
        SettingsTab::System => {
            body = body
                .child(settings_row(
                    "Default terminal",
                    "Profile used by Open Terminal and the context menu.",
                    theme,
                    terminal_controls
                        .into_iter()
                        .chain(terminal_cycle_controls)
                        .collect(),
                ))
                .child(settings_row(
                    "Terminal font",
                    "Monospace face of the docked shell's grid. Ligatures stay off, so a cell is always one character.",
                    theme,
                    font_family_controls,
                ))
                .child(settings_row(
                    "Terminal text size",
                    "Size of the docked shell's grid. Ctrl+plus / Ctrl+minus zoom it there, Ctrl+0 resets it.",
                    theme,
                    terminal_font_controls,
                ))
                .child(settings_row(
                    "Keep running in background",
                    "Hide to the system tray on close for instant reopen.",
                    theme,
                    keep_background_controls,
                ))
                .child(settings_row(
                    "Launch at startup",
                    "Start Onyx silently in the system tray at Windows sign-in.",
                    theme,
                    launch_startup_controls,
                ))
                .child(settings_row(
                    "Default file manager",
                    "Open folders and drives in Onyx by default (reversible per-user).",
                    theme,
                    default_explorer_controls,
                ))
                .child(settings_row(
                    "Intercept Win+E (Legacy HKCU)",
                    "Registry override — ignored on some Windows 11 24H2+ builds.",
                    theme,
                    win_e_intercept_controls,
                ))
                .child(settings_row(
                    "Windows Explorer rollback",
                    "1-click restore removing all per-user default manager and Win+E overrides.",
                    theme,
                    rollback_controls,
                ));
        }
    }

    let mut nav_rail = div()
        .id("settings-nav-rail")
        .role(Role::TabList)
        .aria_label("Settings categories")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(px(SIDEBAR_WIDTH))
        .h_full()
        .p(px(10.0))
        .gap(px(4.0))
        .border_r_1()
        .border_color(theme.border_subtle())
        .bg(theme.bg_surface());

    for tab in SettingsTab::ALL {
        let is_active = tab == active_tab;
        let tab_focus = ring.slot();
        nav_rail = nav_rail.child(
            div()
                .id(format!("settings-tab-{}", tab.label()))
                .role(Role::Tab)
                .aria_label(tab.label())
                .aria_selected(is_active)
                .track_focus(&tab_focus)
                .focus_visible(move |style| a11y::focus_ring_style(theme, style))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(9.0))
                .w_full()
                .h(px(34.0))
                .px(px(10.0))
                .rounded(RADIUS_MD)
                .cursor_pointer()
                .bg(if is_active {
                    theme.bg_selected()
                } else {
                    gpui_kit::transparent_black()
                })
                .border_1()
                .border_color(if is_active {
                    theme.accent_subtle()
                } else {
                    gpui_kit::transparent_black()
                })
                .hover(move |s| if is_active { s } else { s.bg(theme.bg_hover()) })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |explorer, _, _, cx| {
                        explorer.set_settings_tab(tab, cx);
                    }),
                )
                .child(render_glyph(
                    tab.glyph(),
                    px(15.0),
                    if is_active {
                        theme.accent_bright()
                    } else {
                        theme.text_secondary()
                    },
                ))
                .child(
                    div()
                        .text_size(FONT_SM)
                        .font_weight(if is_active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if is_active {
                            theme.text_primary()
                        } else {
                            theme.text_secondary()
                        })
                        .child(tab.label()),
                ),
        );
    }

    let content_split = div()
        .flex()
        .flex_row()
        .flex_1()
        .w_full()
        .min_h(px(0.0))
        .overflow_hidden()
        .child(nav_rail)
        .child(body);

    let header = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .w_full()
        .flex_shrink_0()
        .px(px(18.0))
        .py(px(14.0))
        .border_b_1()
        .border_color(theme.border_subtle())
        .child(render_glyph(
            OnyxGlyph::Settings,
            px(18.0),
            theme.accent_bright(),
        ))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(FONT_LG)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary())
                        .child("Settings"),
                )
                .child(
                    div()
                        .text_size(FONT_XS)
                        .text_color(theme.text_muted())
                        .child("Appearance, browsing behavior, terminal, and search indexing"),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .gap(px(8.0))
                .child(
                    fluent_chip(
                        "settings-esc-chip".into(),
                        "Esc",
                        false,
                        true,
                        theme,
                        Some(Box::new(cx.listener(|explorer, _, window, cx| {
                            explorer.close_settings(window, cx);
                        }))),
                    )
                    .aria_label("Close settings")
                    .aria_keyshortcuts("Escape")
                    .track_focus(&esc_focus)
                    .focus_visible(|style| a11y::focus_ring_style(theme, style)),
                )
                .child(vertical_divider(theme, px(14.0)))
                .child(
                    fluent_action_button(
                        ActionButtonProps {
                            id: "settings-close".into(),
                            glyph: Some(OnyxGlyph::Close),
                            trailing_glyph: None,
                            label: None,
                            active: false,
                            primary: false,
                            danger: false,
                            enabled: true,
                            compact: true,
                            min_width: px(28.0),
                        },
                        theme,
                        cx.listener(|explorer, _, window, cx| explorer.close_settings(window, cx)),
                    )
                    .aria_label("Close settings")
                    .track_focus(&close_focus)
                    .focus_visible(|style| a11y::focus_ring_style(theme, style)),
                ),
        );

    let viewport = window.viewport_size();
    let width = f32::from(viewport.width);
    let height = f32::from(viewport.height);
    let card_w = CARD_WIDTH.min((width - 48.0).max(320.0));
    let card_h = CARD_HEIGHT.min((height - 64.0).max(260.0));
    let anim_p = view.ui_anim.modal_progress(std::time::Instant::now());

    let mut card = div()
        .id("settings-card")
        .role(Role::Dialog)
        .aria_label("Settings")
        .aria_description(format!(
            "Appearance, browsing behavior, terminal and search indexing, {excluded_count} excluded index folders"
        ))
        .relative()
        .flex()
        .flex_col()
        .w(px(card_w))
        .h(px(card_h))
        .mt(px((1.0 - anim_p) * 10.0))
        .opacity(0.18 + 0.82 * anim_p)
        .rounded(RADIUS_LG)
        .border_1()
        .border_color(theme.border_strong())
        .bg(theme.bg_elevated())
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(header)
        .child(content_split);

    if theme.is_celestial() {
        card = card.child(
            div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .h(px(2.0))
                .bg(theme.accent_bar_horizontal()),
        );
    }

    Some(
        deferred(
            div()
                .id("settings-backdrop")
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.bg_backdrop())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|explorer, _, window, cx| {
                        explorer.close_settings(window, cx);
                    }),
                )
                .on_scroll(|_, _, cx| {
                    cx.stop_propagation();
                })
                .child(card),
        )
        .with_priority(SETTINGS_LAYER),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_cycling_wraps_through_all_profiles() {
        assert_eq!(next_terminal("wt"), "pwsh");
        assert_eq!(next_terminal("pwsh"), "cmd");
        assert_eq!(next_terminal("cmd"), "wt");
        assert_eq!(next_terminal("  POWERSHELL "), "cmd");
        assert_eq!(next_terminal("unknown"), "pwsh");
    }

    #[test]
    fn dark_mode_resolution_covers_explicit_modes() {
        assert!(resolve_dark_mode(ThemeMode::Dark));
        assert!(resolve_dark_mode(ThemeMode::Oled));
        assert!(resolve_dark_mode(ThemeMode::Umbra));
        assert!(!resolve_dark_mode(ThemeMode::Light));
        assert!(resolve_oled_mode(ThemeMode::Oled));
        assert!(!resolve_oled_mode(ThemeMode::Dark));
        assert!(!resolve_oled_mode(ThemeMode::Light));
    }

    #[test]
    fn labels_match_the_slint_settings_copy() {
        assert_eq!(theme_label(ThemeMode::Dark), "Dark");
        assert_eq!(theme_label(ThemeMode::Oled), "OLED");
        assert_eq!(theme_label(ThemeMode::Light), "Light");
        assert_eq!(theme_label(ThemeMode::System), "System");
        assert_eq!(theme_label(ThemeMode::Umbra), "Umbra");
        assert_eq!(view_label(ViewMode::Details), "Details");
        assert_eq!(view_label(ViewMode::List), "Details");
        assert_eq!(view_label(ViewMode::Grid), "Grid");
        assert_eq!(toggle_label(true), "On");
        assert_eq!(toggle_label(false), "Off");
    }

    #[test]
    fn excluded_dir_labels_elide_beyond_the_visible_limit() {
        let dirs: Vec<PathBuf> = (0..5)
            .map(|index| PathBuf::from(format!("C:\\excluded{index}")))
            .collect();
        let labels = excluded_dir_labels(&dirs);
        assert_eq!(labels.len(), MAX_VISIBLE_EXCLUDED_DIRS);
        assert_eq!(labels.first().map(String::as_str), Some("C:\\excluded0"));
        assert_eq!(hidden_excluded_count(&dirs), 2);

        let empty: Vec<PathBuf> = Vec::new();
        assert!(excluded_dir_labels(&empty).is_empty());
        assert_eq!(hidden_excluded_count(&empty), 0);
    }
}
