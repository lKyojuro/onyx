//! 40px action & view toolbar matching `crates/onyx-ui/ui/components/toolbar.slint`.

use crate::components::tooltip::with_tooltip;
use crate::components::{ActionButtonProps, fluent_action_button, vertical_divider};
use crate::explorer::OnyxExplorer;
use crate::icons::OnyxGlyph;
use gpui_kit::{
    Context, InteractiveElement, IntoElement, Orientation, ParentElement, Role,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use onyx_core::{GridSize, GroupByMode, SortColumn, SortDirection, ViewMode};

fn sort_trailing_glyph(view: &OnyxExplorer, column: SortColumn) -> Option<OnyxGlyph> {
    let sort_spec = view.pane_sort_spec(view.active_pane);
    if sort_spec.column == column {
        Some(match sort_spec.direction {
            SortDirection::Ascending => OnyxGlyph::SortAscending,
            SortDirection::Descending => OnyxGlyph::SortDescending,
        })
    } else {
        None
    }
}

/// Renders the 40px toolbar with file operations, sort controls, layout/view toggles,
/// terminal, properties, and theme switcher.
pub fn render_toolbar(
    view: &OnyxExplorer,
    window: &Window,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let theme = view.theme;
    let in_recycle_bin = view.is_recycle_bin_mode();
    let has_selection = view.has_selection();
    let selection_is_archive = view.selection_is_archive();
    let can_paste = view.can_paste();
    let can_undo = view.can_undo();
    let can_redo = view.can_redo();
    let can_restore = view.can_restore_selection();
    let terminal_visible = view.terminal_visible;
    let can_empty_recycle_bin = view.can_empty_recycle_bin();
    let viewport_w: f32 = window.viewport_size().width.into();
    let compact_labels = viewport_w < 1020.0;

    let mut left_group = div()
        .id("tb-file-actions")
        .role(Role::Toolbar)
        .aria_label(if in_recycle_bin {
            "Recycle Bin actions"
        } else {
            "File actions"
        })
        .aria_orientation(Orientation::Horizontal)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(3.0));

    if in_recycle_bin {
        left_group = left_group
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-restore".into(),
                        glyph: Some(OnyxGlyph::Undo),
                        trailing_glyph: None,
                        label: if compact_labels {
                            None
                        } else {
                            Some("Restore")
                        },
                        active: false,
                        primary: true,
                        danger: false,
                        enabled: can_restore,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.restore_selected_recycle_item(cx)),
                )
                .aria_label("Restore selected item"),
                "Restore selected item",
                None,
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-empty-recycle-bin".into(),
                        glyph: Some(OnyxGlyph::Trash),
                        trailing_glyph: None,
                        label: if compact_labels {
                            None
                        } else {
                            Some("Empty Recycle Bin")
                        },
                        active: false,
                        primary: false,
                        danger: true,
                        enabled: can_empty_recycle_bin,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, window, cx| {
                        explorer.prompt_empty_recycle_bin(window, cx);
                    }),
                )
                .aria_label("Empty Recycle Bin"),
                "Empty Recycle Bin",
                None,
                theme,
            ))
            .child(vertical_divider(theme, px(16.0)));
    } else {
        left_group = left_group
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-new-folder".into(),
                        glyph: Some(OnyxGlyph::FolderPlus),
                        trailing_glyph: None,
                        label: if compact_labels { None } else { Some("New") },
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: true,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, window, cx| explorer.prompt_new_folder(window, cx)),
                )
                .aria_label("New folder"),
                "New folder",
                Some("Ctrl+Shift+N"),
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-new-file".into(),
                        glyph: Some(OnyxGlyph::File),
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
                    cx.listener(|explorer, _, window, cx| explorer.prompt_new_file(window, cx)),
                )
                .aria_label("New file"),
                "New file",
                None,
                theme,
            ))
            .child(vertical_divider(theme, px(16.0)))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-cut".into(),
                        glyph: Some(OnyxGlyph::Cut),
                        trailing_glyph: None,
                        label: None,
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: has_selection,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.cut_selection(cx)),
                )
                .aria_label("Cut"),
                "Cut",
                Some("Ctrl+X"),
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-copy".into(),
                        glyph: Some(OnyxGlyph::Copy),
                        trailing_glyph: None,
                        label: None,
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: has_selection,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.copy_selection(cx)),
                )
                .aria_label("Copy"),
                "Copy",
                Some("Ctrl+C"),
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-paste".into(),
                        glyph: Some(OnyxGlyph::Paste),
                        trailing_glyph: None,
                        label: None,
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: can_paste,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.paste(cx)),
                )
                .aria_label("Paste"),
                "Paste",
                Some("Ctrl+V"),
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-rename".into(),
                        glyph: Some(OnyxGlyph::Rename),
                        trailing_glyph: None,
                        label: None,
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: has_selection,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, window, cx| explorer.prompt_rename(window, cx)),
                )
                .aria_label("Rename"),
                "Rename",
                Some("F2"),
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-duplicate".into(),
                        glyph: Some(OnyxGlyph::Duplicate),
                        trailing_glyph: None,
                        label: None,
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: has_selection,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.duplicate_selection(cx)),
                )
                .aria_label("Duplicate"),
                "Duplicate",
                Some("Ctrl+D"),
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-recycle".into(),
                        glyph: Some(OnyxGlyph::Trash),
                        trailing_glyph: None,
                        label: None,
                        active: false,
                        primary: false,
                        danger: true,
                        enabled: has_selection,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.recycle_selection(cx)),
                )
                .aria_label("Move to Recycle Bin"),
                "Delete to Recycle Bin",
                Some("Del"),
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-undo".into(),
                        glyph: Some(OnyxGlyph::Undo),
                        trailing_glyph: None,
                        label: None,
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: can_undo,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.undo(cx)),
                )
                .aria_label("Undo"),
                "Undo last action",
                Some("Ctrl+Z"),
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-redo".into(),
                        glyph: Some(OnyxGlyph::Redo),
                        trailing_glyph: None,
                        label: None,
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: can_redo,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.redo(cx)),
                )
                .aria_label("Redo"),
                "Redo last undone action",
                Some("Ctrl+Y"),
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-undo-history".into(),
                        glyph: None,
                        trailing_glyph: None,
                        label: Some("History"),
                        active: view.undo_history_open,
                        primary: false,
                        danger: false,
                        enabled: can_undo || can_redo,
                        compact: true,
                        min_width: px(54.0),
                    },
                    theme,
                    cx.listener(|explorer, _, window, cx| explorer.open_undo_history(window, cx)),
                )
                .aria_label("Undo & Redo History"),
                "View Undo & Redo history",
                Some("Ctrl+Shift+H"),
                theme,
            ))
            .child(vertical_divider(theme, px(16.0)))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-compress".into(),
                        glyph: Some(OnyxGlyph::Archive),
                        trailing_glyph: None,
                        label: None,
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: has_selection,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.compress_selection_to_zip(cx)),
                )
                .aria_label("Compress to ZIP"),
                "Compress to ZIP",
                None,
                theme,
            ))
            .child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: "tb-extract".into(),
                        glyph: Some(OnyxGlyph::Download),
                        trailing_glyph: None,
                        label: None,
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: selection_is_archive,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.extract_selected_archive(cx)),
                )
                .aria_label("Extract archive here"),
                "Extract archive here",
                None,
                theme,
            ))
            .child(vertical_divider(theme, px(16.0)));
    }

    let left_group = left_group
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-sort-name".into(),
                    glyph: None,
                    trailing_glyph: sort_trailing_glyph(view, SortColumn::Name),
                    label: Some("Name"),
                    active: view.pane_sort_spec(view.active_pane).column == SortColumn::Name,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| {
                    explorer.sort_by_in(explorer.active_pane, SortColumn::Name, cx);
                }),
            )
            .aria_label("Sort by name"),
        )
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-sort-date".into(),
                    glyph: None,
                    trailing_glyph: sort_trailing_glyph(view, SortColumn::Modified),
                    label: Some("Date"),
                    active: view.pane_sort_spec(view.active_pane).column == SortColumn::Modified,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| {
                    explorer.sort_by_in(explorer.active_pane, SortColumn::Modified, cx);
                }),
            )
            .aria_label("Sort by date modified"),
        )
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-sort-type".into(),
                    glyph: None,
                    trailing_glyph: sort_trailing_glyph(view, SortColumn::Kind),
                    label: Some("Type"),
                    active: view.pane_sort_spec(view.active_pane).column == SortColumn::Kind,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| {
                    explorer.sort_by_in(explorer.active_pane, SortColumn::Kind, cx);
                }),
            )
            .aria_label("Sort by type"),
        )
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-sort-size".into(),
                    glyph: None,
                    trailing_glyph: sort_trailing_glyph(view, SortColumn::Size),
                    label: Some("Size"),
                    active: view.pane_sort_spec(view.active_pane).column == SortColumn::Size,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| {
                    explorer.sort_by_in(explorer.active_pane, SortColumn::Size, cx);
                }),
            )
            .aria_label("Sort by size"),
        )
        .child(vertical_divider(theme, px(16.0)))
        .child(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-group-by".into(),
                    glyph: Some(OnyxGlyph::List),
                    trailing_glyph: None,
                    label: Some(OnyxExplorer::group_by_label(
                        view.pane_group_by(view.active_pane),
                    )),
                    active: view.pane_group_by(view.active_pane) != GroupByMode::None,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.cycle_group_by(cx)),
            )
            .aria_label("Cycle group by mode"),
        );

    let is_grid = view.pane_view_mode(view.active_pane) == ViewMode::Grid;
    let mut right_group = div()
        .id("tb-view-actions")
        .role(Role::Toolbar)
        .aria_label("View and layout actions")
        .aria_orientation(Orientation::Horizontal)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(3.0))
        .child(with_tooltip(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-view-mode".into(),
                    glyph: Some(if is_grid {
                        OnyxGlyph::Grid
                    } else {
                        OnyxGlyph::List
                    }),
                    trailing_glyph: None,
                    label: if compact_labels {
                        None
                    } else if is_grid {
                        Some("Grid")
                    } else {
                        Some("Details")
                    },
                    active: false,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.toggle_view_mode(cx)),
            )
            .aria_label("Toggle view mode"),
            if is_grid {
                "Switch to details view"
            } else {
                "Switch to grid view"
            },
            None,
            theme,
        ));

    if is_grid {
        let active_grid_size = view.pane_grid_size(view.active_pane);
        for size in GridSize::ALL {
            let is_size_active = active_grid_size == size;
            right_group = right_group.child(with_tooltip(
                fluent_action_button(
                    ActionButtonProps {
                        id: format!("tb-grid-size-{}", size.short_label()).into(),
                        glyph: None,
                        trailing_glyph: None,
                        label: Some(size.short_label()),
                        active: is_size_active,
                        primary: false,
                        danger: false,
                        enabled: true,
                        compact: true,
                        min_width: px(24.0),
                    },
                    theme,
                    cx.listener(move |explorer, _, _, cx| explorer.set_grid_size(size, cx)),
                )
                .aria_label(format!("Grid size {}", size.label())),
                format!("Grid size: {} (Ctrl+Wheel)", size.label()),
                None,
                theme,
            ));
        }
    }

    right_group = right_group
        .child(with_tooltip(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-hidden".into(),
                    glyph: Some(OnyxGlyph::Eye),
                    trailing_glyph: None,
                    label: if compact_labels { None } else { Some("Hidden") },
                    active: view.show_hidden,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.toggle_hidden(cx)),
            )
            .aria_label("Toggle hidden files"),
            if view.show_hidden {
                "Hide hidden files"
            } else {
                "Show hidden files"
            },
            Some("Ctrl+H"),
            theme,
        ))
        .child(with_tooltip(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-sidebar".into(),
                    glyph: Some(OnyxGlyph::PanelLeft),
                    trailing_glyph: None,
                    label: if compact_labels {
                        None
                    } else {
                        Some("Sidebar")
                    },
                    active: view.sidebar_visible,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.toggle_sidebar(cx)),
            )
            .aria_label("Show or hide the sidebar"),
            if view.sidebar_visible {
                "Hide sidebar"
            } else {
                "Show sidebar"
            },
            None,
            theme,
        ))
        .child(with_tooltip(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-preview".into(),
                    glyph: Some(OnyxGlyph::PanelRight),
                    trailing_glyph: None,
                    label: if compact_labels {
                        None
                    } else {
                        Some("Preview")
                    },
                    active: view.preview_visible,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.toggle_preview_pane(cx)),
            )
            .aria_label("Toggle preview pane"),
            if view.preview_visible {
                "Hide preview pane"
            } else {
                "Show preview pane"
            },
            Some("Alt+P"),
            theme,
        ))
        .child(with_tooltip(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-dual-pane".into(),
                    glyph: Some(OnyxGlyph::Columns),
                    trailing_glyph: None,
                    label: if compact_labels { None } else { Some("Dual") },
                    active: view.dual_pane,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.toggle_dual_pane(cx)),
            )
            .aria_label("Toggle dual-pane layout"),
            "Toggle dual-pane layout",
            Some("F3"),
            theme,
        ));

    if view.dual_pane {
        right_group = right_group.child(with_tooltip(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-swap-panes".into(),
                    glyph: Some(OnyxGlyph::SwapHorizontal),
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
                cx.listener(|explorer, _, _, cx| explorer.swap_panes(cx)),
            )
            .aria_label("Swap file panes"),
            "Swap file panes",
            None,
            theme,
        ));
    }

    let right_group = right_group
        .child(vertical_divider(theme, px(16.0)))
        .child(with_tooltip(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-terminal".into(),
                    glyph: Some(OnyxGlyph::Terminal),
                    trailing_glyph: None,
                    label: None,
                    active: terminal_visible,
                    primary: false,
                    danger: false,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| explorer.toggle_terminal_panel(window, cx)),
            )
            .aria_label("Toggle the terminal panel"),
            "Terminal",
            Some("Ctrl+Shift+´"),
            theme,
        ))
        .child(with_tooltip(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-properties".into(),
                    glyph: Some(OnyxGlyph::Info),
                    trailing_glyph: None,
                    label: None,
                    active: false,
                    primary: false,
                    danger: false,
                    enabled: has_selection,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.show_properties(cx)),
            )
            .aria_label("Properties"),
            "Properties",
            Some("Alt+Enter"),
            theme,
        ))
        .child(with_tooltip(
            fluent_action_button(
                ActionButtonProps {
                    id: "tb-theme".into(),
                    glyph: Some(if theme.dark_mode {
                        OnyxGlyph::Sun
                    } else {
                        OnyxGlyph::Moon
                    }),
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
                cx.listener(|explorer, _, window, cx| explorer.toggle_theme(window, cx)),
            )
            .aria_label("Switch light or dark theme"),
            if theme.dark_mode {
                "Switch to light theme"
            } else {
                "Switch to dark theme"
            },
            None,
            theme,
        ));

    div()
        .id("onyx-toolbar")
        .role(Role::Toolbar)
        .aria_label("Toolbar")
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .h(px(40.0))
        .flex_shrink_0()
        .px(px(14.0))
        .py(px(6.0))
        .gap(px(4.0))
        .bg(theme.bg_toolbar_fill())
        .border_b_1()
        .border_color(theme.border_subtle())
        .overflow_hidden()
        .child(left_group)
        .child(right_group)
}
