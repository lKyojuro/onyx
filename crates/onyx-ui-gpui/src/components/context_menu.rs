//! Custom theme-aware right-click context menu overlay (deferred layer)
//! matching `crates/onyx-ui/ui/components/context_menu.slint` with a bridge
//! to the native Windows Shell menu (`onyx_windows::show_context_menu`).

use crate::explorer::{OnyxExplorer, PaneId};
use crate::icons::{OnyxGlyph, render_glyph};
use crate::theme::{FONT_SM, FONT_XS, OnyxTheme, RADIUS_LG, RADIUS_SM};
use gpui_kit::{
    Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    StatefulInteractiveElement, Styled, Window, deferred, div, prelude::FluentBuilder, px,
};
use onyx_config::{ColumnConfig, FileColumn};
use onyx_core::FileTag;
use std::path::PathBuf;

const MENU_WIDTH: f32 = 248.0;
const ROW_HEIGHT: f32 = 30.0;
const TAG_STRIP_HEIGHT: f32 = 34.0;
const SEPARATOR_HEIGHT: f32 = 9.0;
const MENU_PADDING: f32 = 10.0;
const VIEWPORT_MARGIN: f32 = 8.0;

/// Returns `true` when `path` has an image file extension supported by Windows
/// desktop wallpaper and lock screen APIs.
#[must_use]
pub fn is_wallpaper_image_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "jpg" | "jpeg" | "png" | "bmp" | "dib" | "gif" | "tif" | "tiff" | "webp"
            )
        })
}

/// Target of an open context menu (item, pane background, Recycle Bin, or Details column header).
#[derive(Debug, Clone, PartialEq)]
pub enum ContextMenuTarget {
    Item {
        index: usize,
        path: PathBuf,
        is_dir: bool,
    },
    Background {
        dir_path: PathBuf,
        pane: PaneId,
        has_folder_override: bool,
    },
    ColumnHeader {
        pane: PaneId,
        column: Option<FileColumn>,
        columns: ColumnConfig,
        has_folder_override: bool,
    },
    RecycleItem {
        index: usize,
        can_restore: bool,
    },
    RecycleBackground {
        has_items: bool,
    },
}

/// Actions exposed by the custom context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextMenuAction {
    Open,
    OpenInNewTab,
    OpenWith,
    SetDesktopWallpaper,
    SetLockScreenWallpaper,
    Cut,
    Copy,
    Paste,
    CopyPath,
    Rename,
    BatchRename,
    Duplicate,
    CompressZip,
    Compress7z,
    ToggleTag(FileTag),
    ClearTags,
    OpenInTerminal,
    OpenInFolderApp(usize),
    Properties,
    RecycleBin,
    Restore,
    EmptyRecycleBin,
    NewFolder,
    NewFile,
    CalculateFolderSizes,
    Refresh,
    ShowMoreOptions,
    ToggleColumn(PaneId, FileColumn),
    MoveColumnLeft(PaneId, FileColumn),
    MoveColumnRight(PaneId, FileColumn),
    ResetColumnWidths(PaneId),
    ResetFolderView(PaneId),
}

/// Runtime state for the currently displayed context menu overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextMenuState {
    pub target: ContextMenuTarget,
    pub anchor_x: f32,
    pub anchor_y: f32,
    pub can_paste: bool,
    pub focused_index: Option<usize>,
    pub folder_apps: Vec<(usize, String)>,
}

impl ContextMenuState {
    /// Creates a new context menu state at the given window coordinates.
    #[must_use]
    pub const fn new(
        target: ContextMenuTarget,
        anchor_x: f32,
        anchor_y: f32,
        can_paste: bool,
    ) -> Self {
        Self {
            target,
            anchor_x,
            anchor_y,
            can_paste,
            focused_index: None,
            folder_apps: Vec::new(),
        }
    }

    /// Attaches the discovered/configured "Open in <App>" entries for directory menus.
    #[must_use]
    pub fn with_folder_apps(mut self, folder_apps: Vec<(usize, String)>) -> Self {
        self.folder_apps = folder_apps;
        self
    }

    /// Returns the ordered list of actionable entries for keyboard navigation.
    #[must_use]
    pub fn actionable_items(&self) -> Vec<MenuItemSpec> {
        build_menu_entries_with_apps(&self.target, self.can_paste, &self.folder_apps)
            .into_iter()
            .filter_map(|entry| match entry {
                MenuEntry::Item(spec) => Some(spec),
                MenuEntry::AppItem { app_index, .. } => Some(MenuItemSpec {
                    action: ContextMenuAction::OpenInFolderApp(app_index),
                    label: "Open in App",
                    glyph: OnyxGlyph::ArrowUpRight,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }),
                MenuEntry::TagStrip(_) | MenuEntry::Separator => None,
            })
            .collect()
    }

    /// Moves keyboard focus forward or backward through menu items.
    pub fn move_focus(&mut self, delta: isize) {
        let count = self.actionable_items().len();
        if count == 0 {
            self.focused_index = None;
            return;
        }
        let next = match self.focused_index {
            Some(current) => {
                if delta >= 0 {
                    (current + delta as usize) % count
                } else {
                    let step = delta.unsigned_abs() % count;
                    (current + count - step) % count
                }
            }
            None => {
                if delta < 0 {
                    count - 1
                } else {
                    0
                }
            }
        };
        self.focused_index = Some(next);
    }

    /// Returns the currently focused enabled action, if any.
    #[must_use]
    pub fn focused_action(&self) -> Option<ContextMenuAction> {
        let idx = self.focused_index?;
        let items = self.actionable_items();
        let item = items.get(idx)?;
        item.enabled.then_some(item.action)
    }
}

/// Visual specification for a single row in the context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuItemSpec {
    pub action: ContextMenuAction,
    pub label: &'static str,
    pub glyph: OnyxGlyph,
    pub shortcut: Option<&'static str>,
    pub enabled: bool,
    pub danger: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MenuEntry {
    Item(MenuItemSpec),
    AppItem { app_index: usize, label: String },
    TagStrip(PathBuf),
    Separator,
}

#[cfg(test)]
fn build_menu_entries(target: &ContextMenuTarget, can_paste: bool) -> Vec<MenuEntry> {
    build_menu_entries_with_apps(target, can_paste, &[])
}

fn build_menu_entries_with_apps(
    target: &ContextMenuTarget,
    can_paste: bool,
    folder_apps: &[(usize, String)],
) -> Vec<MenuEntry> {
    match target {
        ContextMenuTarget::Item { path, is_dir, .. } => {
            let mut entries = Vec::with_capacity(20);
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::Open,
                label: "Open",
                glyph: OnyxGlyph::ArrowUpRight,
                shortcut: Some("Enter"),
                enabled: true,
                danger: false,
            }));
            if *is_dir {
                entries.push(MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::OpenInNewTab,
                    label: "Open in New Tab",
                    glyph: OnyxGlyph::Plus,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }));
            } else {
                entries.push(MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::OpenWith,
                    label: "Open With...",
                    glyph: OnyxGlyph::File,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }));
                if is_wallpaper_image_path(path) {
                    entries.push(MenuEntry::Item(MenuItemSpec {
                        action: ContextMenuAction::SetDesktopWallpaper,
                        label: "Set as Desktop Background",
                        glyph: OnyxGlyph::Image,
                        shortcut: None,
                        enabled: true,
                        danger: false,
                    }));
                    entries.push(MenuEntry::Item(MenuItemSpec {
                        action: ContextMenuAction::SetLockScreenWallpaper,
                        label: "Set as Lock Screen",
                        glyph: OnyxGlyph::Desktop,
                        shortcut: None,
                        enabled: true,
                        danger: false,
                    }));
                }
            }
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::Cut,
                label: "Cut",
                glyph: OnyxGlyph::Cut,
                shortcut: Some("Ctrl+X"),
                enabled: true,
                danger: false,
            }));
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::Copy,
                label: "Copy",
                glyph: OnyxGlyph::Copy,
                shortcut: Some("Ctrl+C"),
                enabled: true,
                danger: false,
            }));
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::Paste,
                label: "Paste",
                glyph: OnyxGlyph::Paste,
                shortcut: Some("Ctrl+V"),
                enabled: can_paste,
                danger: false,
            }));
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::CopyPath,
                label: "Copy Path",
                glyph: OnyxGlyph::Copy,
                shortcut: None,
                enabled: true,
                danger: false,
            }));
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::Rename,
                label: "Rename",
                glyph: OnyxGlyph::Rename,
                shortcut: Some("F2"),
                enabled: true,
                danger: false,
            }));
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::BatchRename,
                label: "Batch Rename...",
                glyph: OnyxGlyph::Rename,
                shortcut: Some("Ctrl+Shift+R"),
                enabled: true,
                danger: false,
            }));
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::Duplicate,
                label: "Duplicate",
                glyph: OnyxGlyph::Duplicate,
                shortcut: None,
                enabled: true,
                danger: false,
            }));
            if *is_dir || !onyx_operations::is_supported_archive_path(path) {
                entries.push(MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::CompressZip,
                    label: "Compress to ZIP",
                    glyph: OnyxGlyph::Archive,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }));
                entries.push(MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::Compress7z,
                    label: "Compress to 7z",
                    glyph: OnyxGlyph::Archive,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }));
            }
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::OpenInTerminal,
                label: "Open in Terminal",
                glyph: OnyxGlyph::Terminal,
                shortcut: None,
                enabled: true,
                danger: false,
            }));
            if *is_dir {
                for (app_index, app_label) in folder_apps {
                    entries.push(MenuEntry::AppItem {
                        app_index: *app_index,
                        label: format!("Open in {app_label}"),
                    });
                }
            }
            if *is_dir {
                entries.push(MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::CalculateFolderSizes,
                    label: "Calculate folder sizes",
                    glyph: OnyxGlyph::Folder,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }));
            }
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::Properties,
                label: "Properties",
                glyph: OnyxGlyph::Info,
                shortcut: Some("Alt+Enter"),
                enabled: true,
                danger: false,
            }));
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::RecycleBin,
                label: "Move to Recycle Bin",
                glyph: OnyxGlyph::Trash,
                shortcut: Some("Del"),
                enabled: true,
                danger: true,
            }));
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::TagStrip(path.clone()));
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::ShowMoreOptions,
                label: "Show more options",
                glyph: OnyxGlyph::ChevronRight,
                shortcut: None,
                enabled: true,
                danger: false,
            }));
            entries
        }
        ContextMenuTarget::Background {
            pane,
            has_folder_override,
            ..
        } => {
            let mut entries = vec![
                MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::Paste,
                    label: "Paste",
                    glyph: OnyxGlyph::Paste,
                    shortcut: Some("Ctrl+V"),
                    enabled: can_paste,
                    danger: false,
                }),
                MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::NewFolder,
                    label: "New Folder",
                    glyph: OnyxGlyph::FolderPlus,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }),
                MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::NewFile,
                    label: "New File",
                    glyph: OnyxGlyph::File,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }),
                MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::OpenInTerminal,
                    label: "Open in Terminal",
                    glyph: OnyxGlyph::Terminal,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }),
            ];
            for (app_index, app_label) in folder_apps {
                entries.push(MenuEntry::AppItem {
                    app_index: *app_index,
                    label: format!("Open in {app_label}"),
                });
            }
            entries.extend([
                MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::Refresh,
                    label: "Refresh",
                    glyph: OnyxGlyph::Refresh,
                    shortcut: Some("F5"),
                    enabled: true,
                    danger: false,
                }),
                MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::CalculateFolderSizes,
                    label: "Calculate folder sizes",
                    glyph: OnyxGlyph::Folder,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }),
            ]);
            if *has_folder_override {
                entries.push(MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::ResetFolderView(*pane),
                    label: "Reset folder view",
                    glyph: OnyxGlyph::Undo,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                }));
            }
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::ShowMoreOptions,
                label: "Show more options",
                glyph: OnyxGlyph::ChevronRight,
                shortcut: None,
                enabled: true,
                danger: false,
            }));
            entries
        }
        ContextMenuTarget::ColumnHeader {
            pane,
            column,
            columns,
            has_folder_override,
        } => {
            let mut entries = Vec::with_capacity(10);
            for col in [FileColumn::Modified, FileColumn::Kind, FileColumn::Size] {
                let visible = columns.is_visible(col);
                let label = match (col, visible) {
                    (FileColumn::Modified, true) => "Hide Date modified",
                    (FileColumn::Modified, false) => "Show Date modified",
                    (FileColumn::Kind, true) => "Hide Type",
                    (FileColumn::Kind, false) => "Show Type",
                    (FileColumn::Size, true) => "Hide Size",
                    (FileColumn::Size, false) => "Show Size",
                    (FileColumn::Name, _) => "Name",
                };
                entries.push(MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::ToggleColumn(*pane, col),
                    label,
                    glyph: OnyxGlyph::Eye,
                    shortcut: if visible { Some("Shown") } else { None },
                    enabled: true,
                    danger: false,
                }));
            }
            if let Some(col) = *column
                && !col.is_required()
            {
                let pos = columns.columns.iter().position(|spec| spec.id == col);
                let can_move_left = pos.is_some_and(|idx| idx > 1);
                let can_move_right = pos.is_some_and(|idx| idx + 1 < columns.columns.len());
                entries.push(MenuEntry::Separator);
                entries.push(MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::MoveColumnLeft(*pane, col),
                    label: "Move column left",
                    glyph: OnyxGlyph::Back,
                    shortcut: None,
                    enabled: can_move_left,
                    danger: false,
                }));
                entries.push(MenuEntry::Item(MenuItemSpec {
                    action: ContextMenuAction::MoveColumnRight(*pane, col),
                    label: "Move column right",
                    glyph: OnyxGlyph::Forward,
                    shortcut: None,
                    enabled: can_move_right,
                    danger: false,
                }));
            }
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::ResetColumnWidths(*pane),
                label: "Reset column widths",
                glyph: OnyxGlyph::Columns,
                shortcut: None,
                enabled: true,
                danger: false,
            }));
            entries.push(MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::ResetFolderView(*pane),
                label: "Reset folder view",
                glyph: OnyxGlyph::Undo,
                shortcut: None,
                enabled: *has_folder_override,
                danger: false,
            }));
            entries
        }
        ContextMenuTarget::RecycleItem { can_restore, .. } => vec![
            MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::Restore,
                label: "Restore",
                glyph: OnyxGlyph::Undo,
                shortcut: Some("Enter"),
                enabled: *can_restore,
                danger: false,
            }),
            MenuEntry::Separator,
            MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::Refresh,
                label: "Refresh",
                glyph: OnyxGlyph::Refresh,
                shortcut: Some("F5"),
                enabled: true,
                danger: false,
            }),
        ],
        ContextMenuTarget::RecycleBackground { has_items } => vec![
            MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::EmptyRecycleBin,
                label: "Empty Recycle Bin",
                glyph: OnyxGlyph::Trash,
                shortcut: None,
                enabled: *has_items,
                danger: true,
            }),
            MenuEntry::Separator,
            MenuEntry::Item(MenuItemSpec {
                action: ContextMenuAction::Refresh,
                label: "Refresh",
                glyph: OnyxGlyph::Refresh,
                shortcut: Some("F5"),
                enabled: true,
                danger: false,
            }),
        ],
    }
}

fn estimate_menu_height(entries: &[MenuEntry]) -> f32 {
    let mut height = MENU_PADDING;
    for entry in entries {
        height += match entry {
            MenuEntry::Item(_) | MenuEntry::AppItem { .. } => ROW_HEIGHT + 1.0,
            MenuEntry::TagStrip(_) => TAG_STRIP_HEIGHT + 1.0,
            MenuEntry::Separator => SEPARATOR_HEIGHT + 1.0,
        };
    }
    height
}

/// Clamps the floating context menu inside the window viewport with an 8px safety margin.
#[must_use]
pub fn clamp_menu_position(
    anchor_x: f32,
    anchor_y: f32,
    menu_w: f32,
    menu_h: f32,
    viewport_w: f32,
    viewport_h: f32,
) -> (f32, f32) {
    let max_x = (viewport_w - menu_w - VIEWPORT_MARGIN).max(VIEWPORT_MARGIN);
    let max_y = (viewport_h - menu_h - VIEWPORT_MARGIN).max(VIEWPORT_MARGIN);
    (
        anchor_x.clamp(VIEWPORT_MARGIN, max_x),
        anchor_y.clamp(VIEWPORT_MARGIN, max_y),
    )
}

/// Renders the deferred custom context menu overlay when open.
pub fn render_context_menu_overlay(
    view: &OnyxExplorer,
    window: &Window,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    let state = view.context_menu.as_ref()?;
    let theme = view.theme;
    // The menu card owns the keyboard while open; arrow keys move the
    // highlighted entry, which is reported as the active descendant.
    view.modals.menu.begin();
    let card_focus = view.modals.menu.slot();
    let entries = build_menu_entries_with_apps(&state.target, state.can_paste, &state.folder_apps);
    let menu_h = estimate_menu_height(&entries);

    let viewport = window.viewport_size();
    let viewport_w: f32 = viewport.width.into();
    let viewport_h: f32 = viewport.height.into();
    let (left_x, top_y) = clamp_menu_position(
        state.anchor_x,
        state.anchor_y,
        MENU_WIDTH,
        menu_h,
        viewport_w,
        viewport_h,
    );

    let calm_dark = theme.dark_mode && !theme.is_celestial();
    let mut card = div()
        .id("onyx-context-menu-card")
        .role(Role::Menu)
        .aria_label("Context menu")
        .track_focus(&card_focus)
        .absolute()
        .left(px(left_x))
        .top(px(top_y))
        .w(px(MENU_WIDTH))
        .flex()
        .flex_col()
        .p(px(6.0))
        .gap(px(1.0))
        .rounded(RADIUS_LG)
        .border_1()
        .border_color(if calm_dark {
            theme.glass_pill_border()
        } else {
            theme.border_strong()
        })
        .bg(theme.bg_elevated())
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        });

    let mut action_idx = 0usize;
    for (entry_idx, entry) in entries.into_iter().enumerate() {
        match entry {
            MenuEntry::Separator => {
                card = card.child(
                    div()
                        .id(("ctx-sep", entry_idx))
                        .w_full()
                        .h(px(SEPARATOR_HEIGHT))
                        .flex()
                        .items_center()
                        .px(px(8.0))
                        .child(div().w_full().h(px(1.0)).bg(theme.border_subtle())),
                );
            }
            MenuEntry::Item(spec) => {
                let is_highlighted = state.focused_index == Some(action_idx);
                card = card.child(render_menu_row(
                    action_idx,
                    spec,
                    None,
                    is_highlighted,
                    theme,
                    cx,
                ));
                action_idx += 1;
            }
            MenuEntry::AppItem { app_index, label } => {
                let is_highlighted = state.focused_index == Some(action_idx);
                let spec = MenuItemSpec {
                    action: ContextMenuAction::OpenInFolderApp(app_index),
                    label: "",
                    glyph: OnyxGlyph::ArrowUpRight,
                    shortcut: None,
                    enabled: true,
                    danger: false,
                };
                card = card.child(render_menu_row(
                    action_idx,
                    spec,
                    Some(label),
                    is_highlighted,
                    theme,
                    cx,
                ));
                action_idx += 1;
            }
            MenuEntry::TagStrip(ref item_path) => {
                let active_tags = view.tags_for_entry(item_path);
                card = card.child(render_tag_strip_row(active_tags, theme, cx));
            }
        }
    }

    // Full-viewport transparent backdrop closes the menu on any outside click.
    let overlay = div()
        .id("onyx-context-menu-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|explorer, _, window, cx| {
                explorer.close_context_menu(window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|explorer, _, window, cx| {
                explorer.close_context_menu(window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(|explorer, _, window, cx| {
                explorer.close_context_menu(window, cx);
                cx.stop_propagation();
            }),
        )
        .child(card);

    Some(deferred(overlay).with_priority(30))
}

fn render_menu_row(
    idx: usize,
    spec: MenuItemSpec,
    label_override: Option<String>,
    is_highlighted: bool,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement + use<> {
    let icon_color = if spec.danger && is_highlighted && spec.enabled {
        theme.danger()
    } else if is_highlighted && spec.enabled {
        theme.accent_bright()
    } else {
        theme.text_secondary()
    };

    let label_color = if spec.danger && is_highlighted && spec.enabled {
        theme.danger()
    } else {
        theme.text_primary()
    };

    let base_bg = if !spec.enabled {
        gpui_kit::transparent_black()
    } else if spec.danger && is_highlighted {
        theme.danger_bg()
    } else if is_highlighted {
        theme.bg_hover()
    } else {
        gpui_kit::transparent_black()
    };

    let display_label = label_override.unwrap_or_else(|| spec.label.to_string());
    let mut row = div()
        .id(("ctx-menu-row", idx))
        .role(Role::MenuItem)
        .aria_label(display_label.clone())
        .aria_selected(is_highlighted)
        .when(is_highlighted, |row| row.aria_active_descendant())
        .when_some(spec.shortcut, |row, shortcut| {
            row.aria_keyshortcuts(shortcut)
        })
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .h(px(ROW_HEIGHT))
        .px(px(10.0))
        .gap(px(9.0))
        .rounded(RADIUS_SM)
        .bg(base_bg)
        .opacity(if spec.enabled { 1.0 } else { 0.42 });

    if spec.enabled {
        let action = spec.action;
        row = row
            .cursor_pointer()
            .hover(move |s| {
                if spec.danger {
                    s.bg(theme.danger_bg())
                } else {
                    s.bg(theme.bg_hover())
                }
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |explorer, _, window, cx| {
                cx.stop_propagation();
                explorer.execute_context_menu_action(action, window, cx);
            }));
    }

    row = row
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .w(px(16.0))
                .flex_shrink_0()
                .child(render_glyph(spec.glyph, px(15.0), icon_color)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_SM)
                .font_weight(if is_highlighted && spec.enabled {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(label_color)
                .child(display_label),
        );

    if let Some(shortcut) = spec.shortcut {
        row = row.child(
            div()
                .flex_shrink_0()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child(shortcut),
        );
    }

    row
}

fn render_tag_strip_row(
    active_tags: &[FileTag],
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let mut dots_row = div()
        .id("ctx-tag-strip")
        .role(Role::Toolbar)
        .aria_label("Tags")
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .h(px(TAG_STRIP_HEIGHT))
        .px(px(10.0))
        .gap(px(4.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .text_size(FONT_XS)
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_muted())
                .child("Tags"),
        );

    let mut palette = div().flex().flex_row().items_center().gap(px(5.0));
    for tag in FileTag::ALL {
        let is_set = active_tags.contains(&tag);
        let action = ContextMenuAction::ToggleTag(tag);
        palette = palette.child(
            div()
                .id(("ctx-tag-dot", tag as usize))
                .role(Role::Button)
                .aria_label(format!("Tag {}", tag.label()))
                .aria_selected(is_set)
                .flex()
                .items_center()
                .justify_center()
                .w(px(18.0))
                .h(px(18.0))
                .rounded_full()
                .border_1()
                .border_color(if is_set {
                    theme.text_primary()
                } else {
                    gpui_kit::transparent_black()
                })
                .cursor_pointer()
                .hover(move |s| s.bg(theme.bg_hover()))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |explorer, _, window, cx| {
                    cx.stop_propagation();
                    explorer.execute_context_menu_action(action, window, cx);
                }))
                .child(
                    div()
                        .w(px(11.0))
                        .h(px(11.0))
                        .rounded_full()
                        .bg(gpui_kit::rgb(tag.hex_color())),
                ),
        );
    }

    if !active_tags.is_empty() {
        palette = palette.child(
            div()
                .id("ctx-tag-clear")
                .role(Role::Button)
                .aria_label("Clear tags")
                .flex()
                .items_center()
                .justify_center()
                .w(px(18.0))
                .h(px(18.0))
                .rounded(RADIUS_SM)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.bg_hover()))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|explorer, _, window, cx| {
                    cx.stop_propagation();
                    explorer.execute_context_menu_action(ContextMenuAction::ClearTags, window, cx);
                }))
                .child(render_glyph(OnyxGlyph::Close, px(11.0), theme.text_muted())),
        );
    }

    dots_row = dots_row.child(palette);
    dots_row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_keeps_menu_inside_viewport() {
        let (x, y) = clamp_menu_position(1200.0, 780.0, 248.0, 320.0, 1280.0, 800.0);
        assert!((x - (1280.0 - 248.0 - 8.0)).abs() < 1e-4);
        assert!((y - (800.0 - 320.0 - 8.0)).abs() < 1e-4);

        let (x2, y2) = clamp_menu_position(-20.0, 2.0, 248.0, 320.0, 1280.0, 800.0);
        assert!((x2 - 8.0).abs() < 1e-4);
        assert!((y2 - 8.0).abs() < 1e-4);
    }

    #[test]
    fn item_and_background_menus_contain_required_actions() {
        let dir_state = ContextMenuState::new(
            ContextMenuTarget::Item {
                index: 0,
                path: PathBuf::from(r"C:\Temp\Folder"),
                is_dir: true,
            },
            40.0,
            40.0,
            true,
        );
        let dir_actions: Vec<ContextMenuAction> = dir_state
            .actionable_items()
            .into_iter()
            .map(|item| item.action)
            .collect();
        assert!(dir_actions.contains(&ContextMenuAction::Open));
        assert!(dir_actions.contains(&ContextMenuAction::OpenInNewTab));
        assert!(dir_actions.contains(&ContextMenuAction::Cut));
        assert!(dir_actions.contains(&ContextMenuAction::Copy));
        assert!(dir_actions.contains(&ContextMenuAction::Paste));
        assert!(dir_actions.contains(&ContextMenuAction::Rename));
        assert!(dir_actions.contains(&ContextMenuAction::Duplicate));
        assert!(dir_actions.contains(&ContextMenuAction::CopyPath));
        assert!(dir_actions.contains(&ContextMenuAction::RecycleBin));
        assert!(dir_actions.contains(&ContextMenuAction::Properties));
        assert!(dir_actions.contains(&ContextMenuAction::ShowMoreOptions));

        let file_state = ContextMenuState::new(
            ContextMenuTarget::Item {
                index: 1,
                path: PathBuf::from(r"C:\Temp\file.txt"),
                is_dir: false,
            },
            40.0,
            40.0,
            false,
        );
        let file_actions: Vec<ContextMenuAction> = file_state
            .actionable_items()
            .into_iter()
            .map(|item| item.action)
            .collect();
        assert!(!file_actions.contains(&ContextMenuAction::OpenInNewTab));
        assert!(file_actions.contains(&ContextMenuAction::CompressZip));
        assert!(file_actions.contains(&ContextMenuAction::Compress7z));
        assert!(file_actions.contains(&ContextMenuAction::ShowMoreOptions));

        let archive_state = ContextMenuState::new(
            ContextMenuTarget::Item {
                index: 2,
                path: PathBuf::from(r"C:\Temp\bundle.7z"),
                is_dir: false,
            },
            40.0,
            40.0,
            false,
        );
        let archive_actions: Vec<ContextMenuAction> = archive_state
            .actionable_items()
            .into_iter()
            .map(|item| item.action)
            .collect();
        assert!(!archive_actions.contains(&ContextMenuAction::CompressZip));
        assert!(!archive_actions.contains(&ContextMenuAction::Compress7z));

        let item_entries = build_menu_entries(&file_state.target, false);
        assert!(
            item_entries
                .iter()
                .any(|e| matches!(e, MenuEntry::TagStrip(_)))
        );

        let bg_state = ContextMenuState::new(
            ContextMenuTarget::Background {
                dir_path: PathBuf::from(r"C:\Temp"),
                pane: PaneId::Primary,
                has_folder_override: false,
            },
            40.0,
            40.0,
            false,
        );
        let bg_entries = build_menu_entries(&bg_state.target, false);
        assert!(
            !bg_entries
                .iter()
                .any(|e| matches!(e, MenuEntry::TagStrip(_)))
        );
        let bg_actions: Vec<ContextMenuAction> = bg_state
            .actionable_items()
            .into_iter()
            .map(|item| item.action)
            .collect();
        assert!(bg_actions.contains(&ContextMenuAction::Paste));
        assert!(bg_actions.contains(&ContextMenuAction::NewFolder));
        assert!(bg_actions.contains(&ContextMenuAction::Refresh));
        assert!(bg_actions.contains(&ContextMenuAction::ShowMoreOptions));

        let col_state = ContextMenuState::new(
            ContextMenuTarget::ColumnHeader {
                pane: PaneId::Primary,
                column: Some(FileColumn::Kind),
                columns: ColumnConfig::default(),
                has_folder_override: true,
            },
            120.0,
            60.0,
            false,
        );
        let col_actions: Vec<ContextMenuAction> = col_state
            .actionable_items()
            .into_iter()
            .map(|item| item.action)
            .collect();
        assert!(col_actions.contains(&ContextMenuAction::ToggleColumn(
            PaneId::Primary,
            FileColumn::Modified
        )));
        assert!(col_actions.contains(&ContextMenuAction::MoveColumnLeft(
            PaneId::Primary,
            FileColumn::Kind
        )));
        assert!(col_actions.contains(&ContextMenuAction::ResetColumnWidths(PaneId::Primary)));
        assert!(col_actions.contains(&ContextMenuAction::ResetFolderView(PaneId::Primary)));
    }

    #[test]
    fn keyboard_focus_wraps_cleanly() {
        let mut state = ContextMenuState::new(
            ContextMenuTarget::Background {
                dir_path: PathBuf::from(r"C:\Temp"),
                pane: PaneId::Primary,
                has_folder_override: false,
            },
            10.0,
            10.0,
            true,
        );
        assert_eq!(state.focused_index, None);
        state.move_focus(1);
        assert_eq!(state.focused_index, Some(0));
        assert_eq!(state.focused_action(), Some(ContextMenuAction::Paste));
        state.move_focus(-1);
        assert_eq!(
            state.focused_action(),
            Some(ContextMenuAction::ShowMoreOptions)
        );
    }

    #[test]
    fn recycle_bin_menus_expose_restore_and_empty_actions() {
        let restorable = ContextMenuState::new(
            ContextMenuTarget::RecycleItem {
                index: 0,
                can_restore: true,
            },
            16.0,
            16.0,
            false,
        );
        let items = restorable.actionable_items();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].action, ContextMenuAction::Restore);
        assert!(items[0].enabled);
        assert_eq!(items[1].action, ContextMenuAction::Refresh);

        let unrestorable = ContextMenuState::new(
            ContextMenuTarget::RecycleItem {
                index: 0,
                can_restore: false,
            },
            16.0,
            16.0,
            false,
        );
        assert!(!unrestorable.actionable_items()[0].enabled);

        let populated_bg = ContextMenuState::new(
            ContextMenuTarget::RecycleBackground { has_items: true },
            16.0,
            16.0,
            false,
        );
        let bg_items = populated_bg.actionable_items();
        assert_eq!(bg_items.len(), 2);
        assert_eq!(bg_items[0].action, ContextMenuAction::EmptyRecycleBin);
        assert!(bg_items[0].enabled);
        assert!(bg_items[0].danger);

        let empty_bg = ContextMenuState::new(
            ContextMenuTarget::RecycleBackground { has_items: false },
            16.0,
            16.0,
            false,
        );
        assert!(!empty_bg.actionable_items()[0].enabled);
    }
}
