//! Details & Grid file list with real Windows Shell icons, sortable column headers,
//! proportional folder/file size bars, and virtualized scrolling (`uniform_list`).

use crate::components::a11y;
use crate::components::drag_drop::DropTarget;
use crate::components::smooth_scroll::{VIEWPORT_FALLBACK_PX, content_height, visible_rows};
use crate::components::tooltip::with_tooltip;
use crate::components::{FluentButtonProps, fluent_button, fluent_chip};
use crate::explorer::{OnyxExplorer, PaneId};
use crate::icons::{
    OnyxGlyph, entry_icon_key, render_folder_svg_styled, render_glyph, render_glyph_rotated,
};
use crate::theme::{FONT_MD, FONT_SM, FONT_XS, OnyxTheme, RADIUS_LG, RADIUS_MD, RADIUS_SM};
use gpui_kit::{
    Context, Entity, ExternalPaths, FontWeight, ImageSource, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, ParentElement, Pixels,
    RenderImage, Role, ScrollEvent, StatefulInteractiveElement, Styled, StyledImage,
    component::input::{Input, InputState},
    div, img,
    prelude::FluentBuilder,
    px,
};
use onyx_config::{ColumnConfig, FileColumn, SplitOrientation};
use onyx_core::{
    BreadcrumbSegment, FileEntry, FileTag, GridSize, GroupByMode, SortColumn, SortDirection,
    TreeRow, ViewMode, build_breadcrumbs, format_bytes, format_timestamp, group_indices,
};
use onyx_fs::GitFileStatus;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

/// Inserts zero-width break opportunities after `_`, `-`, and `.` so long unbroken
/// filenames wrap cleanly across two lines inside Grid cards.
fn soft_wrap_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 8);
    let mut chars = name.chars().peekable();
    while let Some(ch) = chars.next() {
        out.push(ch);
        if matches!(ch, '_' | '-' | '.') && chars.peek().is_some() {
            out.push('\u{200B}');
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct RowAnimState {
    opacity: f32,
    offset_y: f32,
    scale: f32,
    absorb_pulse: f32,
}

impl Default for RowAnimState {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            offset_y: 0.0,
            scale: 1.0,
            absorb_pulse: 0.0,
        }
    }
}

fn entry_anim_state(
    view: &OnyxExplorer,
    entry_path: &Path,
    now: Instant,
    reduced_motion: bool,
) -> RowAnimState {
    if reduced_motion {
        return RowAnimState::default();
    }
    let tree_slide = view.ui_anim.tree_child_slide_progress(entry_path, now);
    let land_pop = view.ui_anim.land_pop_progress(entry_path, now);
    let absorb_pulse = view
        .ui_anim
        .absorb_pulse_intensity(entry_path, now)
        .unwrap_or(0.0);
    let (opacity, offset_y, base_scale) = if let Some(t) = tree_slide {
        (t, -3.0 * (1.0 - t), 1.0)
    } else if let Some(t) = land_pop {
        (t, 4.0 * (1.0 - t), 0.92 + 0.08 * t)
    } else {
        (1.0, 0.0, 1.0)
    };
    let scale = base_scale * (1.0 + 0.06 * absorb_pulse);
    RowAnimState {
        opacity,
        offset_y,
        scale,
        absorb_pulse,
    }
}

#[derive(Debug, Clone, Copy)]
struct LayoutColumn {
    id: FileColumn,
    width: f32,
}

/// Active drag state while resizing a Details column divider.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveColumnResize {
    pub pane: PaneId,
    pub column: FileColumn,
    pub start_x: f32,
    pub start_width: f32,
}

/// Active drag state while reordering a non-Name Details column header.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveColumnReorder {
    pub pane: PaneId,
    pub column: FileColumn,
    pub start_x: f32,
    pub current_x: f32,
    pub dragging: bool,
    pub target_column: Option<FileColumn>,
}

fn divider_id_for(col: FileColumn, pane_index: usize) -> (&'static str, usize) {
    match col {
        FileColumn::Name => ("col-resize-name", pane_index),
        FileColumn::Modified => ("col-resize-date", pane_index),
        FileColumn::Kind => ("col-resize-type", pane_index),
        FileColumn::Size => ("col-resize-size", pane_index),
    }
}

fn divider_tooltip_for(col: FileColumn) -> &'static str {
    match col {
        FileColumn::Name => "Resize Name column",
        FileColumn::Modified => "Resize Date column (double-click to reset)",
        FileColumn::Kind => "Resize Type column (double-click to reset)",
        FileColumn::Size => "Resize Size column (double-click to reset)",
    }
}

fn compute_layout_columns(cols: &ColumnConfig, pane_w: f32) -> Vec<LayoutColumn> {
    let show_date_col = pane_w >= 370.0;
    let show_type_col = pane_w >= 520.0;
    let mut out = Vec::with_capacity(cols.columns.len());
    for spec in &cols.columns {
        if !spec.visible && !spec.id.is_required() {
            continue;
        }
        match spec.id {
            FileColumn::Name => out.push(LayoutColumn {
                id: FileColumn::Name,
                width: 0.0,
            }),
            FileColumn::Modified if show_date_col => out.push(LayoutColumn {
                id: FileColumn::Modified,
                width: cols.width_for(FileColumn::Modified),
            }),
            FileColumn::Kind if show_type_col => out.push(LayoutColumn {
                id: FileColumn::Kind,
                width: cols.width_for(FileColumn::Kind),
            }),
            FileColumn::Size => {
                let raw = cols.width_for(FileColumn::Size);
                out.push(LayoutColumn {
                    id: FileColumn::Size,
                    width: if pane_w >= 520.0 { raw } else { raw.min(80.0) },
                });
            }
            _ => {}
        }
    }
    if !out.iter().any(|c| c.id == FileColumn::Name) {
        out.insert(
            0,
            LayoutColumn {
                id: FileColumn::Name,
                width: 0.0,
            },
        );
    }
    let max_meta_w = (pane_w - 150.0).max(68.0);
    let total_meta_w: f32 = out
        .iter()
        .filter(|c| c.id != FileColumn::Name)
        .map(|c| c.width)
        .sum();
    if total_meta_w > max_meta_w && total_meta_w > 0.0 {
        let scale = max_meta_w / total_meta_w;
        for c in &mut out {
            if c.id != FileColumn::Name {
                c.width *= scale;
            }
        }
    }
    out
}

/// Computes responsive grid column count for the requested [`GridSize`] tile preset.
#[must_use]
pub fn compute_grid_columns_for(pane_width: f32, grid_size: GridSize) -> usize {
    (((pane_width - 24.0) / grid_size.tile_min_width()).floor() as usize).max(1)
}

/// Computes responsive grid column count at the default Medium preset (`124px` min tile width).
#[allow(dead_code)]
#[must_use]
pub fn compute_grid_columns(pane_width: f32) -> usize {
    (((pane_width - 24.0) / 140.0).floor() as usize).max(1)
}

/// Renders a file pane (`PaneId::Primary` or `PaneId::Secondary`) in Details or Grid mode.
pub fn render_file_pane(
    view: &OnyxExplorer,
    pane_id: PaneId,
    pane_w: f32,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let theme = view.theme;
    let anim_now = Instant::now();
    let reduced_motion = cx.reduce_motion();
    let pane_w = pane_w.max(200.0);
    let pane_view_mode = view.pane_view_mode(pane_id);
    let grid_size = view.pane_grid_size(pane_id);
    let pane_group_by = view.pane_group_by(pane_id);
    let pane_columns = view.pane_columns(pane_id);
    let layout_cols = compute_layout_columns(pane_columns, pane_w);
    let grid_cols = compute_grid_columns_for(pane_w, grid_size);

    let is_dual = view.dual_pane;
    let is_active_pane = !is_dual || view.active_pane == pane_id;
    let entries = view.pane_entries(pane_id);
    let is_loading = view.pane_is_loading(pane_id);
    let error_message = view.pane_error_message(pane_id);
    let sort_spec = view.pane_sort_spec(pane_id);
    let entry_count = entries.len();
    let selection = view
        .pane_selected_index(pane_id)
        .and_then(|index| entries.get(index));
    // Spoken list state: how many entries, what is selected, sort, view mode.
    let list_description =
        a11y::list_state_description(entry_count, selection, sort_spec, pane_view_mode);
    let list_label = if is_dual {
        match pane_id {
            PaneId::Primary => "Directory contents, primary pane",
            PaneId::Secondary => "Directory contents, secondary pane",
        }
    } else {
        "Directory contents"
    };

    let pane_container_id = match pane_id {
        PaneId::Primary => "onyx-pane-primary",
        PaneId::Secondary => "onyx-pane-secondary",
    };
    let pane_index = match pane_id {
        PaneId::Primary => 0usize,
        PaneId::Secondary => 1usize,
    };

    let is_drag_drop_target = is_dual
        && view.tab_drag.as_ref().is_some_and(|d| {
            d.active && d.source_pane != pane_id && d.hover_drop_pane == Some(pane_id)
        });

    let mut pane = div()
        .id(pane_container_id)
        .flex()
        .flex_col()
        .h_full()
        .bg(theme.bg_surface())
        .overflow_hidden()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |explorer, _, window, cx| {
                explorer.set_active_pane(pane_id, window, cx);
            }),
        );

    if is_drag_drop_target {
        pane = pane.border_2().border_color(theme.accent_bright());
        if theme.is_celestial() {
            pane = pane.rounded(px(10.0));
        }
    } else if theme.is_celestial() {
        pane = pane
            .rounded(px(10.0))
            .border_1()
            .border_color(if is_dual && is_active_pane {
                theme.accent_border()
            } else {
                theme.border_subtle()
            });
    }

    let is_horizontal_split = is_dual && view.split_orientation == SplitOrientation::Horizontal;
    if is_horizontal_split {
        pane = pane.flex_1().w_full().min_w(px(0.0)).min_h(px(0.0));
    } else if is_dual {
        pane = pane.w(px(pane_w)).flex_shrink_0();
    } else {
        pane = pane.flex_1().min_w(px(0.0));
    }

    // Symmetrical Dual-Pane header: inline pane tabs + inline mini-nav & clickable breadcrumbs
    if is_dual {
        let display_path = view.pane_location_label(pane_id);
        let pane_label = match (pane_id, view.split_orientation) {
            (PaneId::Primary, SplitOrientation::Vertical) => "Left",
            (PaneId::Secondary, SplitOrientation::Vertical) => "Right",
            (PaneId::Primary, SplitOrientation::Horizontal) => "Top",
            (PaneId::Secondary, SplitOrientation::Horizontal) => "Bottom",
        };
        let count_label = if entries.len() == 1 {
            "1 item".to_string()
        } else {
            format!("{} items", entries.len())
        };
        let header_id = match pane_id {
            PaneId::Primary => "pane-hdr-primary",
            PaneId::Secondary => "pane-hdr-secondary",
        };
        let pane_tabs = view.pane_tabs(pane_id);
        let active_tab_idx = view.pane_active_tab_index(pane_id);
        let tab_len = pane_tabs.len();

        let mut pane_tab_strip = div()
            .id(("pane-tab-strip", pane_index))
            .role(Role::TabList)
            .aria_label(format!("{pane_label} pane tabs"))
            .flex()
            .flex_row()
            .items_end()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .gap(px(3.0))
            .overflow_hidden();

        for (tab_idx, tab) in pane_tabs.iter().enumerate() {
            let tab_id = tab.id;
            let is_tab_active = tab_idx == active_tab_idx;
            let is_tab_dragging = view
                .tab_drag
                .as_ref()
                .is_some_and(|d| d.active && d.source_pane == pane_id && d.tab_id == tab_id);
            let tab_title = if tab.title.is_empty() {
                "Tab".to_string()
            } else {
                tab.title.clone()
            };
            let drag_title = tab_title.clone();
            let show_close = tab_len > 1 || pane_id == PaneId::Secondary;

            let pane_tab_id = if pane_index == 0 {
                ("pane-tab-p", tab_id)
            } else {
                ("pane-tab-s", tab_id)
            };
            let mut tab_pill = div()
                .id(pane_tab_id)
                .role(Role::Tab)
                .aria_label(tab_title.clone())
                .aria_selected(is_tab_active)
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(64.0))
                .max_w(px(168.0))
                .h(if is_tab_active { px(26.0) } else { px(23.0) })
                .mb(if is_tab_active { px(0.0) } else { px(3.0) })
                .px(px(8.0))
                .gap(px(4.0))
                .cursor_pointer()
                .bg(if is_tab_active {
                    theme.bg_surface()
                } else {
                    gpui_kit::transparent_black()
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |explorer, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        explorer.switch_pane_tab(pane_id, tab_id, cx);
                        explorer.begin_tab_drag(
                            pane_id,
                            tab_id,
                            drag_title.clone(),
                            (f32::from(ev.position.x), f32::from(ev.position.y)),
                            cx,
                        );
                    }),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |explorer, _, _, cx| {
                        cx.stop_propagation();
                        explorer.close_pane_tab(pane_id, tab_id, cx);
                    }),
                );

            if is_tab_dragging {
                tab_pill = tab_pill.opacity(0.45);
            }

            if is_tab_active {
                tab_pill = tab_pill
                    .rounded_tl(px(6.0))
                    .rounded_tr(px(6.0))
                    .border_t_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(if is_active_pane {
                        theme.accent_border()
                    } else {
                        theme.border_subtle()
                    })
                    .child(
                        div()
                            .absolute()
                            .top(px(0.0))
                            .left(px(5.0))
                            .right(px(5.0))
                            .h(px(2.0))
                            .rounded(px(1.0))
                            .bg(theme.accent_bar_horizontal()),
                    );
            } else {
                tab_pill = tab_pill
                    .rounded(px(5.0))
                    .hover(move |s| s.bg(theme.bg_hover()));
            }

            tab_pill = tab_pill.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(FONT_XS)
                    .font_weight(if is_tab_active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(if is_tab_active {
                        theme.text_primary()
                    } else {
                        theme.text_secondary()
                    })
                    .child(tab_title.clone()),
            );

            if show_close {
                let pane_tab_close_id = if pane_index == 0 {
                    ("pane-tab-close-p", tab_id)
                } else {
                    ("pane-tab-close-s", tab_id)
                };
                tab_pill = tab_pill.child(with_tooltip(
                    div()
                        .id(pane_tab_close_id)
                        .role(Role::Button)
                        .aria_label(format!("Close tab {tab_title}"))
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded(RADIUS_SM)
                        .opacity(if is_tab_active { 0.9 } else { 0.55 })
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.bg_pressed()).opacity(1.0))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(move |explorer, _, _, cx| {
                            cx.stop_propagation();
                            explorer.close_pane_tab(pane_id, tab_id, cx);
                        }))
                        .child(render_glyph(OnyxGlyph::Close, px(10.0), theme.text_muted())),
                    "Close tab",
                    None,
                    theme,
                ));
            }

            pane_tab_strip = pane_tab_strip.child(tab_pill);
        }

        pane_tab_strip = pane_tab_strip.child(
            div()
                .flex()
                .items_center()
                .h(px(26.0))
                .pb(px(1.0))
                .child(with_tooltip(
                    fluent_button(
                        FluentButtonProps {
                            id: ("pane-new-tab", pane_index).into(),
                            glyph: Some(OnyxGlyph::Plus),
                            label: None,
                            active: false,
                            enabled: true,
                            compact: true,
                            min_width: px(22.0),
                        },
                        theme,
                        cx.listener(move |explorer, _, _, cx| {
                            cx.stop_propagation();
                            explorer.new_pane_tab(pane_id, cx);
                        }),
                    )
                    .aria_label(format!("New tab in {pane_label} pane")),
                    "New tab in this pane",
                    None,
                    theme,
                )),
        );

        let mut tab_row = div()
            .id(("pane-tab-row", pane_index))
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(px(30.0))
            .flex_shrink_0()
            .px(px(6.0))
            .gap(px(4.0))
            .bg(if is_active_pane {
                theme.bg_chrome()
            } else {
                theme.bg_surface_alt()
            })
            .border_b_1()
            .border_color(theme.border_subtle())
            .child(pane_tab_strip);

        if is_drag_drop_target {
            tab_row = tab_row.child(
                div()
                    .flex_shrink_0()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(RADIUS_SM)
                    .bg(theme.accent_subtle())
                    .border_1()
                    .border_color(theme.accent_bright())
                    .text_size(FONT_XS)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.accent_bright())
                    .child("Drop tab here"),
            );
        } else if pane_id == PaneId::Secondary {
            tab_row = tab_row.child(with_tooltip(
                fluent_button(
                    FluentButtonProps {
                        id: "pane-close-split".into(),
                        glyph: Some(OnyxGlyph::Close),
                        label: None,
                        active: false,
                        enabled: true,
                        compact: true,
                        min_width: px(22.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| {
                        cx.stop_propagation();
                        explorer.toggle_dual_pane(cx);
                    }),
                )
                .aria_label("Close split pane"),
                "Close split view",
                Some("F3"),
                theme,
            ));
        }

        // Row 2: Per-pane mini Back / Forward / Up + clickable compact breadcrumbs
        let can_back = view.pane_can_go_back(pane_id);
        let can_forward = view.pane_can_go_forward(pane_id);
        let can_up = view.pane_can_go_up(pane_id);

        let mut crumbs = if view.pane_shows_recycle_bin(pane_id) {
            vec![BreadcrumbSegment {
                label: "Recycle Bin".to_string(),
                path: view.pane_path(pane_id).to_path_buf(),
            }]
        } else {
            build_breadcrumbs(view.pane_path(pane_id))
        };
        let truncated = crumbs.len() > 4;
        if truncated {
            crumbs = crumbs.split_off(crumbs.len() - 4);
        }

        let mut crumb_strip = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w(px(0.0))
            .gap(px(2.0))
            .overflow_hidden();

        if truncated {
            crumb_strip = crumb_strip
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(FONT_XS)
                        .text_color(theme.text_muted())
                        .child("..."),
                )
                .child(render_glyph(
                    OnyxGlyph::ChevronRight,
                    px(10.0),
                    theme.text_muted(),
                ));
        }

        let shown_len = crumbs.len();
        for (c_idx, seg) in crumbs.into_iter().enumerate() {
            if c_idx > 0 {
                crumb_strip = crumb_strip.child(render_glyph(
                    OnyxGlyph::ChevronRight,
                    px(10.0),
                    theme.text_muted(),
                ));
            }
            let is_last = c_idx + 1 == shown_len;
            let seg_path = seg.path;
            let pane_crumb_id = if pane_index == 0 {
                ("pane-crumb-p", c_idx)
            } else {
                ("pane-crumb-s", c_idx)
            };
            let mut seg_btn = div()
                .id(pane_crumb_id)
                .role(Role::Button)
                .aria_label(format!("Navigate {pane_label} pane to {}", seg.label))
                .flex_shrink_0()
                .px(px(4.0))
                .py(px(2.0))
                .rounded(RADIUS_SM)
                .cursor_pointer()
                .text_size(FONT_XS)
                .text_color(if is_last {
                    theme.text_primary()
                } else {
                    theme.text_secondary()
                })
                .hover(move |s| s.bg(theme.bg_hover()).text_color(theme.text_primary()))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |explorer, _, _, cx| {
                    cx.stop_propagation();
                    explorer.navigate_pane(pane_id, seg_path.clone(), cx);
                }));
            if is_last {
                seg_btn = seg_btn.font_weight(FontWeight::SEMIBOLD);
            }
            crumb_strip = crumb_strip.child(seg_btn.child(seg.label));
        }

        let mut nav_row = div()
            .id(header_id)
            .role(Role::Group)
            .aria_label(format!("{pane_label} pane, {display_path}, {count_label}"))
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(px(30.0))
            .flex_shrink_0()
            .px(px(6.0))
            .gap(px(3.0))
            .bg(if is_active_pane {
                theme.bg_surface()
            } else {
                theme.bg_surface_alt()
            })
            .border_b_1()
            .border_color(if is_active_pane {
                theme.accent_border()
            } else {
                theme.border_subtle()
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .gap(px(1.0))
                    .child(with_tooltip(
                        fluent_button(
                            FluentButtonProps {
                                id: ("pane-back", pane_index).into(),
                                glyph: Some(OnyxGlyph::Back),
                                label: None,
                                active: false,
                                enabled: can_back,
                                compact: true,
                                min_width: px(22.0),
                            },
                            theme,
                            cx.listener(move |explorer, _, _, cx| {
                                cx.stop_propagation();
                                explorer.go_back_pane(pane_id, cx);
                            }),
                        )
                        .aria_label(format!("{pane_label} pane back")),
                        "Back",
                        None,
                        theme,
                    ))
                    .child(with_tooltip(
                        fluent_button(
                            FluentButtonProps {
                                id: ("pane-forward", pane_index).into(),
                                glyph: Some(OnyxGlyph::Forward),
                                label: None,
                                active: false,
                                enabled: can_forward,
                                compact: true,
                                min_width: px(22.0),
                            },
                            theme,
                            cx.listener(move |explorer, _, _, cx| {
                                cx.stop_propagation();
                                explorer.go_forward_pane(pane_id, cx);
                            }),
                        )
                        .aria_label(format!("{pane_label} pane forward")),
                        "Forward",
                        None,
                        theme,
                    ))
                    .child(with_tooltip(
                        fluent_button(
                            FluentButtonProps {
                                id: ("pane-up", pane_index).into(),
                                glyph: Some(OnyxGlyph::Up),
                                label: None,
                                active: false,
                                enabled: can_up,
                                compact: true,
                                min_width: px(22.0),
                            },
                            theme,
                            cx.listener(move |explorer, _, _, cx| {
                                cx.stop_propagation();
                                explorer.go_up_pane(pane_id, cx);
                            }),
                        )
                        .aria_label(format!("{pane_label} pane up one level")),
                        "Up one level",
                        None,
                        theme,
                    )),
            )
            .child(crumb_strip);

        if pane_w >= 420.0 {
            nav_row = nav_row.child(
                div()
                    .flex_shrink_0()
                    .px(px(4.0))
                    .text_size(FONT_XS)
                    .text_color(theme.text_muted())
                    .child(count_label),
            );
        }

        let focus_strip = div()
            .w_full()
            .h(px(2.0))
            .flex_shrink_0()
            .bg(if is_active_pane {
                theme.accent_bar_horizontal()
            } else {
                gpui_kit::solid_background(gpui_kit::transparent_black())
            });

        pane = pane.child(focus_strip).child(tab_row).child(nav_row);
    }

    // Non-blocking top 2px loading bar when refreshing a populated folder
    if is_loading && !entries.is_empty() {
        pane = pane.child(
            div()
                .w_full()
                .h(px(2.0))
                .bg(theme.accent_bright())
                .opacity(0.85),
        );
    }

    // Compact Flatten + Extension Filter chip strip for primary Browse panes
    if pane_id == PaneId::Primary
        && view.list_mode == crate::search_index::ListMode::Browse
        && !view.is_recycle_bin_mode()
        && error_message.is_none()
    {
        let ext_chips = view.available_extension_chips(PaneId::Primary);
        let has_dirs = view.all_entries.iter().any(|e| e.is_dir());
        let show_strip = view.flatten_mode
            || view.extension_filter.is_some()
            || !view.search_query.trim().is_empty()
            || ext_chips.len() >= 2;
        if show_strip {
            let mut strip = div()
                .id("filter-flatten-strip")
                .role(Role::Toolbar)
                .aria_label("Flatten and extension filters")
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .h(px(30.0))
                .flex_shrink_0()
                .px(px(10.0))
                .gap(px(5.0))
                .overflow_hidden()
                .bg(theme.bg_surface_alt())
                .border_b_1()
                .border_color(theme.border_subtle())
                .child(with_tooltip(
                    fluent_chip(
                        "chip-toggle-flatten".into(),
                        if view.flatten_truncated {
                            "Flatten (25k cap)"
                        } else if view.flatten_mode {
                            "Flattened"
                        } else {
                            "Flatten"
                        },
                        view.flatten_mode,
                        true,
                        theme,
                        Some(Box::new(cx.listener(|explorer, _, _, cx| {
                            cx.stop_propagation();
                            explorer.toggle_flatten_mode(cx);
                        }))),
                    ),
                    format!(
                        "Flatten subfolder hierarchy ({})",
                        view.config
                            .keybindings
                            .effective_label("toggle-flatten")
                            .as_deref()
                            .unwrap_or("unbound")
                    ),
                    None,
                    theme,
                ));

            if ext_chips.len() >= 2 || view.extension_filter.is_some() {
                strip = strip.child(fluent_chip(
                    "chip-ext-all".into(),
                    "All",
                    view.extension_filter.is_none(),
                    true,
                    theme,
                    Some(Box::new(cx.listener(|explorer, _, _, cx| {
                        cx.stop_propagation();
                        explorer.set_extension_filter(None, cx);
                    }))),
                ));

                if has_dirs || view.extension_filter.as_deref() == Some("__dir__") {
                    let dirs_active = view.extension_filter.as_deref() == Some("__dir__");
                    strip = strip.child(fluent_chip(
                        "chip-ext-dirs".into(),
                        "Folders",
                        dirs_active,
                        true,
                        theme,
                        Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                            cx.stop_propagation();
                            let next = if explorer.extension_filter.as_deref() == Some("__dir__") {
                                None
                            } else {
                                Some("__dir__".to_string())
                            };
                            explorer.set_extension_filter(next, cx);
                        }))),
                    ));
                }

                for (ext, ext_count) in ext_chips {
                    let active = view.extension_filter.as_deref() == Some(ext.as_str());
                    let ext_click = ext.clone();
                    strip = strip.child(fluent_chip(
                        format!("chip-ext-{ext}").into(),
                        &format!(".{ext} · {ext_count}"),
                        active,
                        true,
                        theme,
                        Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                            cx.stop_propagation();
                            let next = if explorer.extension_filter.as_deref()
                                == Some(ext_click.as_str())
                            {
                                None
                            } else {
                                Some(ext_click.clone())
                            };
                            explorer.set_extension_filter(next, cx);
                        }))),
                    ));
                }
            }

            pane = pane.child(strip);
        }
    }

    // Details column header row
    if pane_view_mode != ViewMode::Grid && error_message.is_none() {
        let mut header_row = div()
            .id(("col-header-row", pane_index))
            .role(Role::Toolbar)
            .aria_label("Column headers, sort or right-click to configure")
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(px(30.0))
            .flex_shrink_0()
            .pl(px(13.0))
            .pr(px(15.0))
            .gap(px(4.0))
            .bg(theme.bg_column_header())
            .border_b_1()
            .border_color(theme.border_subtle())
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    explorer.open_column_header_context_menu(
                        pane_id,
                        None,
                        ev.position,
                        window,
                        cx,
                    );
                }),
            );

        let recycle_bin = view.pane_shows_recycle_bin(pane_id);
        let dragging_col = view
            .column_resize
            .filter(|r| r.pane == pane_id)
            .map(|r| r.column);
        let reorder_drag = view
            .column_reorder
            .filter(|r| r.pane == pane_id && r.dragging);
        let reorder_source = reorder_drag.map(|r| r.column);
        let reorder_target = reorder_drag.and_then(|r| r.target_column);
        for col in &layout_cols {
            let is_reorder_source = reorder_source == Some(col.id);
            let is_reorder_target =
                reorder_target == Some(col.id) && reorder_source != Some(col.id);
            match col.id {
                FileColumn::Name => {
                    header_row = header_row.child(column_header_btn(
                        pane_id,
                        "Name",
                        SortColumn::Name,
                        FileColumn::Name,
                        sort_spec.column,
                        sort_spec.direction,
                        false,
                        None,
                        false,
                        false,
                        theme,
                        cx,
                    ));
                }
                FileColumn::Modified => {
                    header_row = header_row
                        .child(column_resize_handle(
                            pane_id,
                            FileColumn::Modified,
                            pane_index,
                            dragging_col == Some(FileColumn::Modified),
                            theme,
                            cx,
                        ))
                        .child(column_header_btn(
                            pane_id,
                            if recycle_bin {
                                "Date deleted"
                            } else {
                                "Date modified"
                            },
                            SortColumn::Modified,
                            FileColumn::Modified,
                            sort_spec.column,
                            sort_spec.direction,
                            false,
                            Some(px(col.width)),
                            is_reorder_source,
                            is_reorder_target,
                            theme,
                            cx,
                        ));
                }
                FileColumn::Kind => {
                    header_row = header_row
                        .child(column_resize_handle(
                            pane_id,
                            FileColumn::Kind,
                            pane_index,
                            dragging_col == Some(FileColumn::Kind),
                            theme,
                            cx,
                        ))
                        .child(column_header_btn(
                            pane_id,
                            if recycle_bin {
                                "Original location"
                            } else {
                                "Type"
                            },
                            SortColumn::Kind,
                            FileColumn::Kind,
                            sort_spec.column,
                            sort_spec.direction,
                            false,
                            Some(px(col.width)),
                            is_reorder_source,
                            is_reorder_target,
                            theme,
                            cx,
                        ));
                }
                FileColumn::Size => {
                    header_row = header_row
                        .child(column_resize_handle(
                            pane_id,
                            FileColumn::Size,
                            pane_index,
                            dragging_col == Some(FileColumn::Size),
                            theme,
                            cx,
                        ))
                        .child(column_header_btn(
                            pane_id,
                            "Size",
                            SortColumn::Size,
                            FileColumn::Size,
                            sort_spec.column,
                            sort_spec.direction,
                            true,
                            Some(px(col.width)),
                            is_reorder_source,
                            is_reorder_target,
                            theme,
                            cx,
                        ));
                }
            }
        }

        pane = pane.child(header_row);
    }

    // Body: Error / Initial Loading / Empty / Details List / Grid List
    let body = if let Some(err) = error_message {
        div()
            .id(("pane-error", pane_index))
            .role(Role::Alert)
            .aria_label("Unable to open location")
            .aria_description(err.to_string())
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .max_w(px(440.0))
                    .p(px(16.0))
                    .gap(px(6.0))
                    .rounded(RADIUS_LG)
                    .border_1()
                    .border_color(theme.danger())
                    .bg(theme.danger_bg())
                    .child(
                        div()
                            .text_size(FONT_MD)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.danger())
                            .child("Unable to open location"),
                    )
                    .child(
                        div()
                            .text_size(FONT_SM)
                            .text_color(theme.text_primary())
                            .child(err.to_string()),
                    ),
            )
            .into_any_element()
    } else if is_loading && entries.is_empty() {
        div()
            .id(("pane-loading", pane_index))
            .role(Role::Status)
            .aria_label("Loading folder")
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(render_glyph(
                OnyxGlyph::Refresh,
                px(26.0),
                theme.accent_bright(),
            ))
            .child(
                div()
                    .text_size(FONT_MD)
                    .text_color(theme.text_secondary())
                    .child("Loading folder..."),
            )
            .into_any_element()
    } else if entries.is_empty() {
        let has_query = !view.search_query_text().trim().is_empty();
        let recycle_bin = view.pane_shows_recycle_bin(pane_id);
        let (empty_title, empty_hint) = if has_query {
            (
                "No matching items",
                "Try a different search term or clear the search box.",
            )
        } else if recycle_bin {
            (
                "Recycle Bin is empty",
                "Deleted files stay here until you empty the Recycle Bin.",
            )
        } else {
            (
                "This folder is empty",
                "Navigate using the sidebar or address bar.",
            )
        };
        div()
            .id(("pane-empty", pane_index))
            .role(Role::Status)
            .aria_label(empty_title)
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(render_glyph(
                if has_query {
                    OnyxGlyph::Search
                } else if recycle_bin {
                    OnyxGlyph::Trash
                } else {
                    OnyxGlyph::Folder
                },
                px(36.0),
                theme.text_muted(),
            ))
            .child(
                div()
                    .text_size(FONT_MD)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_secondary())
                    .child(empty_title),
            )
            .child(
                div()
                    .text_size(FONT_XS)
                    .text_color(theme.text_muted())
                    .child(empty_hint),
            )
            .into_any_element()
    } else if pane_view_mode == ViewMode::Grid {
        let total = entries.len();
        let row_count = total.div_ceil(grid_cols);
        let grid_id = match pane_id {
            PaneId::Primary => "onyx-file-grid-primary",
            PaneId::Secondary => "onyx-file-grid-secondary",
        };
        let offset = view.pane_list_offset(pane_id);
        let row_h = grid_size.row_height();
        let card_h = grid_size.card_height();
        let measured = view.pane_list_viewport(pane_id);
        let viewport = if measured > 0.0 {
            measured
        } else {
            VIEWPORT_FALLBACK_PX
        };
        let rows = visible_rows(offset, viewport, row_h, row_count);
        let first_row = (offset / row_h).floor().max(0.0) as usize;
        let mut row_els = Vec::with_capacity(rows.len());
        for row_idx in rows {
            let mut row_el = div()
                .flex()
                .flex_row()
                .w_full()
                .h(px(row_h))
                .px(px(10.0))
                .py(px(5.0))
                .gap(px(8.0));

            for col_idx in 0..grid_cols {
                let item_idx = row_idx * grid_cols + col_idx;
                if let Some(entry) = view.pane_entries(pane_id).get(item_idx) {
                    let is_selected = view.pane_is_selected(pane_id, item_idx);
                    let is_lead = view.pane_selected_index(pane_id) == Some(item_idx);
                    let is_drop_hover = view.drag_hover_is(&entry.path);
                    let native_icon = view.icons.get(&entry_icon_key(entry)).map(Arc::clone);
                    let thumbnail = view.thumbnails.get(&entry.path).map(Arc::clone);
                    let git_status = view.entry_git_status(pane_id, &entry.path);
                    let tags = view.tags_for_entry(&entry.path);
                    let (size_label, _) = view.entry_size_info_for(pane_id, entry);
                    let folder_full =
                        is_drop_hover || (entry.is_dir() && view.is_folder_non_empty(&entry.path));
                    let anim = entry_anim_state(view, &entry.path, anim_now, reduced_motion);
                    let is_dragging = view.is_dragging_path(&entry.path);
                    let card = render_grid_card(
                        pane_id,
                        item_idx,
                        total,
                        entry,
                        grid_size,
                        is_selected,
                        is_lead,
                        is_drop_hover,
                        folder_full,
                        native_icon,
                        thumbnail,
                        git_status,
                        tags,
                        size_label,
                        anim,
                        view.theme,
                        cx,
                    );
                    if is_dragging {
                        row_el =
                            row_el.child(div().flex_1().min_w(px(0.0)).opacity(0.28).child(card));
                    } else {
                        row_el = row_el.child(card);
                    }
                } else {
                    row_el = row_el.child(div().flex_1().h(px(card_h)));
                }
            }

            row_els.push(row_el);
        }

        div()
            .id(grid_id)
            .role(Role::List)
            .aria_label(list_label)
            .aria_description(list_description.clone())
            .track_focus(view.pane_focus_handle(pane_id))
            .flex_1()
            .h_full()
            .overflow_hidden()
            .track_scroll(view.pane_list_scroll(pane_id))
            .on_scroll(cx.listener(move |explorer, ev: &ScrollEvent, window, cx| {
                cx.stop_propagation();
                if ev.modifiers.control {
                    explorer.step_grid_size_from_wheel(ev, cx);
                } else {
                    explorer.wheel_list(pane_id, ev, f32::from(window.line_height()), cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .h(px(content_height(row_count, row_h)))
                    .pt(px(first_row as f32 * row_h))
                    .children(row_els),
            )
            .into_any_element()
    } else {
        let count = entries.len();
        let list_id = match pane_id {
            PaneId::Primary => "onyx-file-details-primary",
            PaneId::Secondary => "onyx-file-details-secondary",
        };
        // Owned scroll container: a tracked `ScrollHandle` lets the wheel ease
        // the offset (`smooth_scroll`) instead of jumping item by item.
        let offset = view.pane_list_offset(pane_id);
        let row_h = view.row_height();
        let icon_sz = view.row_icon_size();
        let measured = view.pane_list_viewport(pane_id);
        let viewport = if measured > 0.0 {
            measured
        } else {
            VIEWPORT_FALLBACK_PX
        };

        let (total_visual_rows, row_els) = if pane_group_by == GroupByMode::None {
            let tree_active = view.pane_tree_mode_active(pane_id);
            let tree_rows: &[TreeRow] = if tree_active {
                view.pane_tree_rows(pane_id)
            } else {
                &[]
            };
            let rows = visible_rows(offset, viewport, row_h, count);
            // Hoisted out of the row loop: recomputing this per row rescanned every pane entry.
            let pane_max_bytes = view.pane_max_entry_bytes(pane_id);
            let mut els = Vec::with_capacity(rows.len());
            for idx in rows {
                let (entry, tree_info) = if tree_active {
                    let Some(trow) = tree_rows.get(idx) else {
                        continue;
                    };
                    (
                        &trow.entry,
                        Some((trow.depth, trow.is_dir, trow.is_expanded, trow.is_loading)),
                    )
                } else {
                    let Some(entry) = view.pane_entries(pane_id).get(idx) else {
                        continue;
                    };
                    (entry, None)
                };
                let is_selected = view.pane_is_selected(pane_id, idx);
                let is_lead = view.pane_selected_index(pane_id) == Some(idx);
                let is_drop_hover = view.drag_hover_is(&entry.path);
                let is_insert_line = !entry.is_dir() && view.drag_hover_is_pane_row(pane_id, idx);
                let rename_input = view
                    .is_inline_renaming(pane_id, &entry.path)
                    .then(|| view.inline_rename_input.clone())
                    .flatten();
                let native_icon = view.icons.get(&entry_icon_key(entry)).map(Arc::clone);
                let git_status = view.entry_git_status(pane_id, &entry.path);
                let tags = view.tags_for_entry(&entry.path);
                let flattened_rel_dir = view.entry_flattened_rel_dir(pane_id, entry);
                let (size_label, size_ratio) = view.entry_size_info_with_max(entry, pane_max_bytes);
                let folder_full =
                    is_drop_hover || (entry.is_dir() && view.is_folder_non_empty(&entry.path));
                let anim = entry_anim_state(view, &entry.path, anim_now, reduced_motion);
                let chevron_angle = tree_info.map_or(0.0, |(_, _, is_expanded, _)| {
                    view.ui_anim.tree_chevron_angle_rad(
                        &entry.path,
                        is_expanded,
                        anim_now,
                        reduced_motion,
                    )
                });
                let is_dragging = view.is_dragging_path(&entry.path);
                let row = render_details_row(
                    pane_id,
                    idx,
                    count,
                    entry,
                    tree_info,
                    chevron_angle,
                    is_selected,
                    is_lead,
                    is_drop_hover,
                    folder_full,
                    is_insert_line,
                    rename_input,
                    native_icon,
                    git_status,
                    tags,
                    flattened_rel_dir,
                    size_label,
                    size_ratio,
                    anim,
                    row_h,
                    icon_sz,
                    &layout_cols,
                    view.theme,
                    cx,
                );
                els.push(if is_dragging {
                    div().w_full().opacity(0.32).child(row).into_any_element()
                } else {
                    row.into_any_element()
                });
            }
            (count, els)
        } else {
            enum GroupedRow {
                Header {
                    key: String,
                    label: String,
                    count: usize,
                    collapsed: bool,
                },
                Entry(usize),
            }
            // Headers and counts only: the rows keep the pane's own list, so the grouping
            // carries positions instead of a clone of every entry.
            let groups = group_indices(entries, pane_group_by);
            let mut flat: Vec<GroupedRow> = Vec::with_capacity(count + groups.len());
            let mut entry_cursor = 0usize;
            for group in groups {
                let collapsed = view.is_group_collapsed_in(pane_id, &group.key);
                let group_len = group.len();
                flat.push(GroupedRow::Header {
                    key: group.key,
                    label: group.label,
                    count: group_len,
                    collapsed,
                });
                if !collapsed {
                    for _ in 0..group_len {
                        flat.push(GroupedRow::Entry(entry_cursor));
                        entry_cursor += 1;
                    }
                } else {
                    entry_cursor += group_len;
                }
            }
            let total_rows = flat.len();
            let rows = visible_rows(offset, viewport, row_h, total_rows);
            // Hoisted out of the row loop: recomputing this per row rescanned every pane entry.
            let pane_max_bytes = view.pane_max_entry_bytes(pane_id);
            let mut els = Vec::with_capacity(rows.len());
            for row_idx in rows {
                match &flat[row_idx] {
                    GroupedRow::Header {
                        key,
                        label,
                        count: group_count,
                        collapsed,
                    } => {
                        let toggle_key = key.clone();
                        let header_id = format!("grp-hdr-{pane_index}-{key}");
                        let count_badge = if *group_count == 1 {
                            "1 item".to_string()
                        } else {
                            format!("{group_count} items")
                        };
                        els.push(
                            div()
                                .id(header_id)
                                .role(Role::Button)
                                .aria_label(format!("{label}, {count_badge}"))
                                .aria_expanded(!collapsed)
                                .flex()
                                .flex_row()
                                .items_center()
                                .w_full()
                                .h(px(row_h))
                                .px(px(10.0))
                                .gap(px(6.0))
                                .bg(theme.bg_surface_alt())
                                .border_b_1()
                                .border_color(theme.border_subtle())
                                .cursor_pointer()
                                .hover(move |s| s.bg(theme.bg_hover()))
                                .on_click(cx.listener(move |explorer, _, _, cx| {
                                    explorer.toggle_group_collapsed_in(pane_id, &toggle_key, cx);
                                }))
                                .child(render_glyph(
                                    if *collapsed {
                                        OnyxGlyph::ChevronRight
                                    } else {
                                        OnyxGlyph::ChevronDown
                                    },
                                    px(12.0),
                                    theme.text_muted(),
                                ))
                                .child(
                                    div()
                                        .text_size(FONT_XS)
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.text_primary())
                                        .child(label.clone()),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(RADIUS_SM)
                                        .bg(theme.bg_badge())
                                        .text_size(px(11.0))
                                        .text_color(theme.text_muted())
                                        .child(count_badge),
                                )
                                .into_any_element(),
                        );
                    }
                    GroupedRow::Entry(idx) => {
                        let Some(entry) = view.pane_entries(pane_id).get(*idx) else {
                            continue;
                        };
                        let is_selected = view.pane_is_selected(pane_id, *idx);
                        let is_lead = view.pane_selected_index(pane_id) == Some(*idx);
                        let is_drop_hover = view.drag_hover_is(&entry.path);
                        let is_insert_line =
                            !entry.is_dir() && view.drag_hover_is_pane_row(pane_id, *idx);
                        let rename_input = view
                            .is_inline_renaming(pane_id, &entry.path)
                            .then(|| view.inline_rename_input.clone())
                            .flatten();
                        let native_icon = view.icons.get(&entry_icon_key(entry)).map(Arc::clone);
                        let git_status = view.entry_git_status(pane_id, &entry.path);
                        let tags = view.tags_for_entry(&entry.path);
                        let flattened_rel_dir = view.entry_flattened_rel_dir(pane_id, entry);
                        let (size_label, size_ratio) =
                            view.entry_size_info_with_max(entry, pane_max_bytes);
                        let folder_full = is_drop_hover
                            || (entry.is_dir() && view.is_folder_non_empty(&entry.path));
                        let anim = entry_anim_state(view, &entry.path, anim_now, reduced_motion);
                        els.push(
                            render_details_row(
                                pane_id,
                                *idx,
                                count,
                                entry,
                                None,
                                0.0,
                                is_selected,
                                is_lead,
                                is_drop_hover,
                                folder_full,
                                is_insert_line,
                                rename_input,
                                native_icon,
                                git_status,
                                tags,
                                flattened_rel_dir,
                                size_label,
                                size_ratio,
                                anim,
                                row_h,
                                icon_sz,
                                &layout_cols,
                                view.theme,
                                cx,
                            )
                            .into_any_element(),
                        );
                    }
                }
            }
            (total_rows, els)
        };

        let first_row = (offset / row_h).floor().max(0.0) as usize;
        div()
            .id(list_id)
            .role(Role::List)
            .aria_label(list_label)
            .aria_description(list_description)
            .track_focus(view.pane_focus_handle(pane_id))
            .flex_1()
            .h_full()
            .overflow_hidden()
            .track_scroll(view.pane_list_scroll(pane_id))
            .on_scroll(cx.listener(move |explorer, ev: &ScrollEvent, window, cx| {
                cx.stop_propagation();
                explorer.wheel_list(pane_id, ev, f32::from(window.line_height()), cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .h(px(content_height(total_visual_rows, row_h)))
                    .pt(px(first_row as f32 * row_h))
                    .children(row_els),
            )
            .into_any_element()
    };

    let body_id = match pane_id {
        PaneId::Primary => "onyx-file-pane-body-primary",
        PaneId::Secondary => "onyx-file-pane-body-secondary",
    };

    let pane_drop_hover = view.drag_hover_is_pane(pane_id);
    pane.child(
        div()
            .id(body_id)
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                    explorer.begin_marquee(pane_id, ev, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                    explorer.set_active_pane(pane_id, window, cx);
                    explorer.open_background_context_menu(ev.position, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |explorer, _, _, cx| {
                explorer.set_drop_hover(DropTarget::Pane(pane_id), cx);
            }))
            .border_2()
            .border_color(if pane_drop_hover {
                theme.accent_bright()
            } else {
                gpui_kit::transparent_black()
            })
            .when(pane_drop_hover, |el| el.bg(theme.accent_subtle()))
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style
                    .border_2()
                    .border_color(theme.accent_bright())
                    .bg(theme.accent_subtle())
            })
            .on_drop(
                cx.listener(move |explorer, paths: &ExternalPaths, _window, cx| {
                    cx.stop_propagation();
                    let dest = explorer.pane_path(pane_id).to_path_buf();
                    explorer.handle_external_paths_drop_to(paths, dest, cx);
                }),
            )
            .child(body),
    )
}

fn column_resize_handle(
    pane_id: PaneId,
    column: FileColumn,
    pane_index: usize,
    is_dragging: bool,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let tooltip = divider_tooltip_for(column);
    with_tooltip(
        div()
            .id(divider_id_for(column, pane_index))
            .role(Role::Splitter)
            .aria_label(tooltip)
            .flex()
            .items_center()
            .justify_center()
            .w(px(6.0))
            .h(px(18.0))
            .flex_shrink_0()
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |explorer, ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if ev.click_count >= 2 {
                        explorer.reset_detail_column_width_in(pane_id, column, cx);
                    } else {
                        explorer.begin_column_resize(pane_id, column, f32::from(ev.position.x), cx);
                    }
                }),
            )
            .child(
                div()
                    .w(if is_dragging { px(2.0) } else { px(1.0) })
                    .h_full()
                    .rounded(px(1.0))
                    .bg(if is_dragging {
                        theme.accent_bright()
                    } else {
                        theme.border_subtle()
                    }),
            ),
        tooltip,
        None,
        theme,
    )
}

fn git_status_color(status: GitFileStatus, theme: OnyxTheme) -> gpui_kit::Hsla {
    match status {
        GitFileStatus::Modified => theme.warning(),
        GitFileStatus::Added => theme.success(),
        GitFileStatus::Untracked => theme.accent_bright(),
        GitFileStatus::Deleted | GitFileStatus::Conflicted => theme.danger(),
        GitFileStatus::Renamed => theme.symlink_tint(),
    }
}

fn git_badge_el(status: GitFileStatus, theme: OnyxTheme) -> impl IntoElement {
    let color = git_status_color(status, theme);
    div()
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .px(px(4.0))
        .h(px(15.0))
        .rounded(px(3.0))
        .bg(theme.bg_badge())
        .text_size(px(10.0))
        .font_weight(FontWeight::BOLD)
        .text_color(color)
        .child(status.badge())
}

fn file_tag_dots_el(tags: &[FileTag], theme: OnyxTheme) -> impl IntoElement {
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(3.0))
        .flex_shrink_0();
    for tag in tags {
        row = row.child(
            div()
                .w(px(7.0))
                .h(px(7.0))
                .rounded_full()
                .border_1()
                .border_color(theme.bg_surface())
                .bg(gpui_kit::rgb(tag.hex_color())),
        );
    }
    row
}

#[allow(clippy::too_many_arguments)]
fn column_header_btn(
    pane_id: PaneId,
    label: &'static str,
    column: SortColumn,
    file_column: FileColumn,
    active_column: SortColumn,
    direction: SortDirection,
    align_right: bool,
    width: Option<Pixels>,
    is_reorder_source: bool,
    is_reorder_target: bool,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement + use<> {
    let is_active = column == active_column;
    let col_prefix = match pane_id {
        PaneId::Primary => "p1-col-hdr",
        PaneId::Secondary => "p2-col-hdr",
    };
    let direction_label = match direction {
        SortDirection::Ascending => "ascending",
        SortDirection::Descending => "descending",
    };
    let a11y_label = if is_active {
        format!("Sort by {label}, currently {direction_label}")
    } else {
        format!("Sort by {label}")
    };
    let mut btn = div()
        .id((col_prefix, column as usize))
        .role(Role::ColumnHeader)
        .aria_label(a11y_label)
        .aria_selected(is_active)
        .flex()
        .flex_row()
        .items_center()
        .h(px(26.0))
        .px(px(4.0))
        .gap(px(3.0))
        .rounded(RADIUS_SM)
        .cursor_pointer()
        .hover(move |s| s.bg(theme.bg_hover()))
        .when(is_reorder_source, |el| el.opacity(0.55))
        .when(is_reorder_target, |el| {
            el.border_l_2()
                .border_color(theme.accent_bright())
                .bg(theme.accent_subtle())
        })
        .on_click(cx.listener(move |explorer, _, _, cx| {
            if explorer.consume_suppressed_header_click() {
                return;
            }
            explorer.sort_by_in(pane_id, column, cx);
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                explorer.open_column_header_context_menu(
                    pane_id,
                    Some(file_column),
                    ev.position,
                    window,
                    cx,
                );
            }),
        );

    if file_column != FileColumn::Name {
        btn = btn
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |explorer, ev: &MouseDownEvent, _, cx| {
                    explorer.begin_column_reorder(
                        pane_id,
                        file_column,
                        f32::from(ev.position.x),
                        cx,
                    );
                }),
            )
            .on_mouse_move(cx.listener(move |explorer, _: &MouseMoveEvent, _, cx| {
                explorer.set_column_reorder_target(pane_id, file_column, cx);
            }));
    }

    if align_right {
        btn = btn.justify_end();
    } else {
        btn = btn.justify_start();
    }
    if let Some(w) = width {
        btn = btn.w(w).flex_shrink_0();
    } else {
        btn = btn.flex_1().min_w(px(0.0));
    }

    btn = btn.child(
        div()
            .text_size(FONT_XS)
            .font_weight(if is_active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(if is_active {
                theme.accent_bright()
            } else {
                theme.text_muted()
            })
            .overflow_hidden()
            .whitespace_nowrap()
            .child(label),
    );

    if is_active {
        btn = btn.child(render_glyph(
            match direction {
                SortDirection::Ascending => OnyxGlyph::SortAscending,
                SortDirection::Descending => OnyxGlyph::SortDescending,
            },
            px(12.0),
            theme.accent_bright(),
        ));
    }

    btn
}

fn entry_glyph(
    entry: &FileEntry,
    native_icon: Option<Arc<RenderImage>>,
    size: Pixels,
    folder_full: bool,
    theme: OnyxTheme,
) -> impl IntoElement {
    let is_dir = entry.is_dir();
    let main_icon = if is_dir {
        render_folder_svg_styled(theme.folder_icon_style, folder_full, size).into_any_element()
    } else if let Some(render_img) = native_icon {
        img(ImageSource::Render(render_img))
            .w(size)
            .h(size)
            .object_fit(ObjectFit::Contain)
            .flex_shrink_0()
            .into_any_element()
    } else {
        render_glyph(OnyxGlyph::File, size, theme.file_tint()).into_any_element()
    };

    let mut box_el = div()
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .w(size)
        .h(size)
        .flex_shrink_0()
        .child(main_icon);

    if entry.is_symlink {
        box_el = box_el.child(
            div()
                .absolute()
                .right(px(0.0))
                .bottom(px(0.0))
                .flex()
                .items_center()
                .justify_center()
                .w(px(10.0))
                .h(px(10.0))
                .rounded(px(2.0))
                .bg(theme.bg_surface())
                .border_1()
                .border_color(theme.symlink_tint())
                .child(render_glyph(
                    OnyxGlyph::ArrowUpRight,
                    px(7.0),
                    theme.symlink_tint(),
                )),
        );
    }

    box_el
}

#[allow(clippy::too_many_arguments)]
fn render_details_row(
    pane_id: PaneId,
    idx: usize,
    count: usize,
    entry: &FileEntry,
    tree_info: Option<(usize, bool, bool, bool)>,
    chevron_angle: f32,
    is_selected: bool,
    is_lead: bool,
    is_drop_hover: bool,
    folder_full: bool,
    is_insert_line: bool,
    rename_input: Option<Entity<InputState>>,
    native_icon: Option<Arc<RenderImage>>,
    git_status: Option<GitFileStatus>,
    tags: &[FileTag],
    flattened_rel_dir: Option<String>,
    size_label: String,
    size_ratio: f32,
    anim: RowAnimState,
    row_height: f32,
    icon_size: f32,
    layout_cols: &[LayoutColumn],
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement + use<> {
    let calm_dark = theme.dark_mode && !theme.is_celestial();
    let is_absorbing = anim.absorb_pulse > 0.01;
    let row_border: gpui_kit::Hsla = if is_drop_hover {
        if calm_dark {
            gpui_kit::rgba(0xffffff52).into()
        } else {
            theme.accent_bright()
        }
    } else if is_absorbing {
        let mut pulse_border = if calm_dark {
            theme.text_primary()
        } else {
            theme.accent_bright()
        };
        pulse_border.a = (0.32 * anim.absorb_pulse).clamp(0.0, 1.0);
        pulse_border
    } else if is_selected && !calm_dark {
        theme.accent_border()
    } else {
        gpui_kit::transparent_black()
    };
    let row_bg: gpui_kit::Hsla = if is_drop_hover {
        if calm_dark {
            gpui_kit::rgba(0xffffff1c).into()
        } else {
            theme.accent_subtle()
        }
    } else if is_absorbing {
        let mut pulse_bg = if calm_dark {
            theme.text_primary()
        } else {
            theme.accent_bright()
        };
        pulse_bg.a = (0.14 * anim.absorb_pulse).clamp(0.0, 1.0);
        pulse_bg
    } else if is_selected {
        theme.bg_selected()
    } else {
        gpui_kit::transparent_black()
    };
    let is_dir = entry.is_dir();
    let is_renaming = rename_input.is_some();
    let drag_path = entry.path.clone();
    let hover_path = entry.path.clone();
    let external_drop_path = entry.path.clone();
    let modified_text = format_timestamp(entry.modified);
    let hidden_opacity = if entry.attributes.hidden { 0.62 } else { 1.0 };
    let row_prefix = match pane_id {
        PaneId::Primary => "p1-details-row",
        PaneId::Secondary => "p2-details-row",
    };

    let a11y_label = a11y::entry_label(entry, &size_label, &modified_text);
    let mut inner = div()
        .id((row_prefix, idx))
        .role(Role::ListItem)
        .aria_label(a11y_label)
        .aria_selected(is_selected)
        .aria_position_in_set(idx + 1)
        .aria_size_of_set(count.max(1))
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .h(px(row_height))
        .pl(px(10.0))
        .pr(px(12.0))
        .gap(px(4.0))
        .rounded(RADIUS_MD)
        .border_1()
        .border_color(row_border)
        .bg(row_bg)
        .opacity(hidden_opacity * anim.opacity)
        .when(anim.offset_y.abs() > 0.01, |el| el.mt(px(anim.offset_y)))
        .when(is_absorbing, |el| el.shadow_sm())
        .cursor_pointer()
        .hover(move |s| {
            if !is_selected {
                s.bg(theme.bg_hover())
            } else {
                s
            }
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                if is_renaming {
                    return;
                }
                explorer.handle_entry_mouse_down(
                    pane_id,
                    idx,
                    ev,
                    drag_path.clone(),
                    is_dir,
                    window,
                    cx,
                );
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                explorer.set_active_pane(pane_id, window, cx);
                explorer.open_item_context_menu(idx, ev.position, window, cx);
            }),
        )
        .on_mouse_move(cx.listener(move |explorer, ev: &MouseMoveEvent, _, cx| {
            if explorer.is_drag_armed() {
                let pointer = (f32::from(ev.position.x), f32::from(ev.position.y));
                explorer.update_drag(pointer, ev.modifiers.control, cx);
                if is_dir {
                    explorer.set_drop_hover(DropTarget::Directory(hover_path.clone()), cx);
                } else {
                    explorer.set_drop_hover(
                        DropTarget::PaneRow {
                            pane: pane_id,
                            row_index: idx,
                        },
                        cx,
                    );
                }
                cx.stop_propagation();
            }
        }));

    if is_dir {
        inner = inner
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style
                    .bg(theme.accent_subtle())
                    .border_color(theme.accent_bright())
            })
            .on_drop(
                cx.listener(move |explorer, paths: &ExternalPaths, _window, cx| {
                    cx.stop_propagation();
                    explorer.handle_external_paths_drop_to(paths, external_drop_path.clone(), cx);
                }),
            );
    }

    if is_selected {
        inner = inner.child(
            div()
                .absolute()
                .left(px(0.0))
                .top(px(6.0))
                .bottom(px(6.0))
                .w(px(2.5))
                .rounded_full()
                .bg(theme.selection_indicator()),
        );
    }

    let name_content = if let Some(input_state) = rename_input {
        div()
            .flex_1()
            .min_w(px(0.0))
            .h(px(24.0))
            .px(px(6.0))
            .flex()
            .items_center()
            .rounded(RADIUS_SM)
            .border_1()
            .border_color(theme.border_focus())
            .bg(theme.bg_input())
            .text_size(FONT_SM)
            .text_color(theme.text_primary())
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(|explorer, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.as_str() == "escape" {
                    explorer.cancel_inline_rename(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                Input::new(&input_state)
                    .appearance(false)
                    .aria_label("Rename item")
                    .accessibility_id("inline-rename-input"),
            )
            .into_any_element()
    } else {
        let mut name_text = div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(FONT_SM)
            .text_color(theme.text_primary());
        if is_selected {
            name_text = name_text.font_weight(FontWeight::SEMIBOLD);
        } else if is_dir {
            name_text = name_text.font_weight(FontWeight::MEDIUM);
        }
        name_text.child(entry.name.clone()).into_any_element()
    };

    let mut name_row = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .gap(px(8.0));

    if let Some((depth, can_expand, is_expanded, is_tree_loading)) = tree_info {
        if depth > 0 {
            let guide_color: gpui_kit::Hsla = if theme.dark_mode {
                gpui_kit::rgba(0xffffff0f).into()
            } else {
                theme.border_subtle()
            };
            let mut guides = div()
                .relative()
                .w(px(depth as f32 * 18.0))
                .h_full()
                .flex_shrink_0();
            for i in 0..depth {
                guides = guides.child(
                    div()
                        .absolute()
                        .left(px(9.0 + i as f32 * 18.0))
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .w(px(1.0))
                        .bg(guide_color),
                );
            }
            name_row = name_row.child(guides);
        }
        let chevron_prefix = match pane_id {
            PaneId::Primary => "p1-tree-chev",
            PaneId::Secondary => "p2-tree-chev",
        };
        let chevron_slot = if can_expand {
            let expand_path = entry.path.clone();
            let chevron_color = if is_expanded {
                theme.text_primary()
            } else {
                theme.text_muted()
            };
            let chevron_icon = if is_tree_loading {
                render_glyph(OnyxGlyph::Refresh, px(12.0), chevron_color).into_any_element()
            } else {
                render_glyph_rotated(
                    OnyxGlyph::ChevronRight,
                    px(12.0),
                    chevron_color,
                    chevron_angle,
                )
                .into_any_element()
            };
            div()
                .id((chevron_prefix, idx))
                .role(Role::Button)
                .aria_label(if is_expanded {
                    "Collapse folder"
                } else {
                    "Expand folder"
                })
                .aria_expanded(is_expanded)
                .flex()
                .items_center()
                .justify_center()
                .w(px(20.0))
                .h(px(20.0))
                .flex_shrink_0()
                .rounded(RADIUS_SM)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.bg_hover()))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        explorer.toggle_tree_folder(
                            pane_id,
                            expand_path.clone(),
                            depth,
                            ev.modifiers.alt,
                            window,
                            cx,
                        );
                    }),
                )
                .child(chevron_icon)
                .into_any_element()
        } else {
            div()
                .w(px(20.0))
                .h(px(20.0))
                .flex_shrink_0()
                .into_any_element()
        };
        name_row = name_row.child(chevron_slot);
    }

    name_row = name_row
        .child(entry_glyph(
            entry,
            native_icon,
            px(icon_size),
            folder_full,
            theme,
        ))
        .child(name_content);

    if let Some(rel_dir) = flattened_rel_dir {
        name_row = name_row.child(
            div()
                .flex_shrink_0()
                .max_w(px(170.0))
                .px(px(5.0))
                .py(px(1.0))
                .rounded(RADIUS_SM)
                .bg(theme.bg_badge())
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child(rel_dir),
        );
    }

    if !tags.is_empty() {
        name_row = name_row.child(file_tag_dots_el(tags, theme));
    }

    if let Some(status) = git_status {
        name_row = name_row.child(git_badge_el(status, theme));
    }

    let mut name_row = Some(name_row);
    for col in layout_cols {
        match col.id {
            FileColumn::Name => {
                if let Some(el) = name_row.take() {
                    inner = inner.child(el);
                }
            }
            FileColumn::Modified => {
                inner = inner.child(
                    div()
                        .w(px(col.width + 6.0))
                        .pl(px(10.0))
                        .pr(px(4.0))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_XS)
                        .text_color(theme.text_secondary())
                        .child(modified_text.clone()),
                );
            }
            FileColumn::Kind => {
                inner = inner.child(
                    div()
                        .w(px(col.width + 6.0))
                        .pl(px(10.0))
                        .pr(px(4.0))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(FONT_XS)
                        .text_color(theme.text_secondary())
                        .child(entry.type_label.clone()),
                );
            }
            FileColumn::Size => {
                let mut size_col = div()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_end()
                    .w(px(col.width + 6.0))
                    .h(px(28.0))
                    .pl(px(6.0))
                    .pr(px(4.0))
                    .gap(px(4.0))
                    .flex_shrink_0();

                if is_selected && !is_renaming {
                    size_col = size_col.child(with_tooltip(
                        div()
                            .id(format!("{row_prefix}-preview-{idx}"))
                            .role(Role::Button)
                            .aria_label("Quick preview")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(RADIUS_SM)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.bg_hover()))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|explorer, _, _, cx| {
                                cx.stop_propagation();
                                if !explorer.preview_visible {
                                    explorer.toggle_preview_pane(cx);
                                }
                            }))
                            .child(render_glyph(
                                OnyxGlyph::Eye,
                                px(13.0),
                                theme.text_secondary(),
                            )),
                        "Preview",
                        Some("Space"),
                        theme,
                    ));
                }

                let mut size_pill = div()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_end()
                    .min_w(px(62.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .overflow_hidden();
                if size_ratio > 0.0 {
                    size_pill = size_pill.child(
                        div()
                            .absolute()
                            .top(px(0.0))
                            .bottom(px(0.0))
                            .right(px(0.0))
                            .w(gpui_kit::relative(size_ratio.clamp(0.04, 1.0)))
                            .rounded(px(4.0))
                            .bg(if theme.dark_mode {
                                gpui_kit::rgba(0xffffff0c)
                            } else {
                                gpui_kit::rgba(0x141c290f)
                            }),
                    );
                }
                size_pill = size_pill.child(
                    div()
                        .relative()
                        .text_size(FONT_XS)
                        .text_color(theme.text_muted())
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(size_label.clone()),
                );
                inner = inner.child(size_col.child(size_pill));
            }
        }
    }
    if is_lead {
        inner = inner.aria_active_descendant();
    }

    let row_divider: gpui_kit::Hsla = if calm_dark {
        gpui_kit::rgba(0xffffff08).into()
    } else {
        gpui_kit::transparent_black()
    };
    let mut row_outer = div()
        .relative()
        .flex()
        .items_center()
        .w_full()
        .h(px(row_height))
        .px(px(6.0))
        .child(inner);

    if is_dir {
        row_outer = row_outer.border_b_1().border_color(row_divider);
    } else {
        row_outer = row_outer
            .border_b_2()
            .border_color(row_divider)
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_b_2().border_color(theme.accent_bright())
            })
            .on_drop(
                cx.listener(move |explorer, paths: &ExternalPaths, _window, cx| {
                    cx.stop_propagation();
                    let dest = explorer.pane_path(pane_id).to_path_buf();
                    explorer.handle_external_paths_drop_to(paths, dest, cx);
                }),
            );
        if is_insert_line {
            row_outer = row_outer.child(
                div()
                    .absolute()
                    .left(px(8.0))
                    .right(px(8.0))
                    .bottom(px(0.0))
                    .h(px(2.0))
                    .rounded_full()
                    .bg(theme.accent_bright()),
            );
        }
    }

    row_outer
}

#[allow(clippy::too_many_arguments)]
fn render_grid_card(
    pane_id: PaneId,
    idx: usize,
    count: usize,
    entry: &FileEntry,
    grid_size: GridSize,
    is_selected: bool,
    is_lead: bool,
    is_drop_hover: bool,
    folder_full: bool,
    native_icon: Option<Arc<RenderImage>>,
    thumbnail: Option<Arc<RenderImage>>,
    git_status: Option<GitFileStatus>,
    tags: &[FileTag],
    size_label: String,
    anim: RowAnimState,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement + use<> {
    let calm_dark = theme.dark_mode && !theme.is_celestial();
    let is_absorbing = anim.absorb_pulse > 0.01;
    let card_border: gpui_kit::Hsla = if is_drop_hover {
        if calm_dark {
            gpui_kit::rgba(0xffffff52).into()
        } else {
            theme.accent_bright()
        }
    } else if is_absorbing {
        let mut pulse_border = if calm_dark {
            theme.text_primary()
        } else {
            theme.accent_bright()
        };
        pulse_border.a = (0.32 * anim.absorb_pulse).clamp(0.0, 1.0);
        pulse_border
    } else if is_selected {
        if calm_dark {
            theme.border_subtle()
        } else {
            theme.accent_border()
        }
    } else {
        gpui_kit::transparent_black()
    };
    let card_bg: gpui_kit::Hsla = if is_drop_hover {
        if calm_dark {
            gpui_kit::rgba(0xffffff1c).into()
        } else {
            theme.accent_subtle()
        }
    } else if is_absorbing {
        let mut pulse_bg = if calm_dark {
            theme.text_primary()
        } else {
            theme.accent_bright()
        };
        pulse_bg.a = (0.14 * anim.absorb_pulse).clamp(0.0, 1.0);
        pulse_bg
    } else if is_selected {
        theme.bg_selected()
    } else {
        gpui_kit::transparent_black()
    };
    let sub_label = if !size_label.is_empty() {
        size_label
    } else if !entry.type_label.is_empty() {
        entry.type_label.clone()
    } else if entry.is_dir() {
        "Folder".to_string()
    } else {
        format_bytes(entry.size)
    };
    let card_prefix = match pane_id {
        PaneId::Primary => "p1-grid-card",
        PaneId::Secondary => "p2-grid-card",
    };
    let is_dir = entry.is_dir();
    let drag_path = entry.path.clone();
    let hover_path = entry.path.clone();
    let a11y_label = a11y::entry_label(entry, &sub_label, "");

    let mut name_el = div()
        .w_full()
        .px(px(2.0))
        .text_center()
        .whitespace_normal()
        .line_clamp(2)
        .text_ellipsis()
        .line_height(px(15.0))
        .text_size(FONT_XS)
        .text_color(theme.text_primary());
    if is_selected {
        name_el = name_el.font_weight(FontWeight::SEMIBOLD);
    }

    let thumb_w = grid_size.thumb_width();
    let thumb_h = grid_size.thumb_height();
    let icon_sz = grid_size.icon_size();
    let scaled_thumb_w = thumb_w * anim.scale;
    let scaled_thumb_h = thumb_h * anim.scale;
    let scaled_icon_sz = icon_sz * anim.scale;

    let mut media_box = div()
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .w(px(thumb_w))
        .h(px(thumb_h));

    if let Some(thumb_img) = thumbnail {
        media_box = media_box.child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .w(px(scaled_thumb_w))
                .h(px(scaled_thumb_h))
                .rounded(RADIUS_SM)
                .border_1()
                .border_color(theme.border_subtle())
                .bg(theme.bg_code())
                .overflow_hidden()
                .child(
                    img(ImageSource::Render(thumb_img))
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                ),
        );
    } else {
        media_box = media_box.child(entry_glyph(
            entry,
            native_icon,
            px(scaled_icon_sz),
            folder_full,
            theme,
        ));
    }

    if let Some(status) = git_status {
        media_box = media_box.child(
            div()
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .child(git_badge_el(status, theme)),
        );
    }

    if !tags.is_empty() {
        media_box = media_box.child(
            div()
                .absolute()
                .bottom(px(0.0))
                .left(px(0.0))
                .child(file_tag_dots_el(tags, theme)),
        );
    }

    let mut tile = div()
        .id((card_prefix, idx))
        .role(Role::ListItem)
        .aria_label(a11y_label)
        .aria_selected(is_selected)
        .aria_position_in_set(idx + 1)
        .aria_size_of_set(count.max(1))
        .when(is_lead, |card| card.aria_active_descendant())
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .flex_1()
        .min_w(px(0.0))
        .h(px(grid_size.card_height()))
        .p(px(6.0))
        .gap(px(5.0))
        .rounded(RADIUS_LG)
        .border_1()
        .border_color(card_border)
        .bg(card_bg)
        .opacity((if entry.attributes.hidden { 0.62 } else { 1.0 }) * anim.opacity)
        .when(anim.offset_y.abs() > 0.01, |el| el.mt(px(anim.offset_y)))
        .when(is_absorbing, |el| el.shadow_sm())
        .cursor_pointer()
        .hover(move |s| {
            if !is_selected {
                if calm_dark {
                    s.bg(theme.bg_hover()).border_color(theme.border_subtle())
                } else {
                    s.bg(theme.bg_hover())
                }
            } else {
                s
            }
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                explorer.handle_entry_mouse_down(
                    pane_id,
                    idx,
                    ev,
                    drag_path.clone(),
                    is_dir,
                    window,
                    cx,
                );
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |explorer, ev: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                explorer.set_active_pane(pane_id, window, cx);
                explorer.open_item_context_menu(idx, ev.position, window, cx);
            }),
        )
        .on_mouse_move(cx.listener(move |explorer, ev: &MouseMoveEvent, _, cx| {
            if is_dir && explorer.is_drag_armed() {
                let pointer = (f32::from(ev.position.x), f32::from(ev.position.y));
                explorer.update_drag(pointer, ev.modifiers.control, cx);
                explorer.set_drop_hover(DropTarget::Directory(hover_path.clone()), cx);
                cx.stop_propagation();
            }
        }))
        .when(is_dir, |card| {
            let drop_dir = entry.path.clone();
            card.drag_over::<ExternalPaths>(move |style, _, _, _| {
                style
                    .bg(theme.accent_subtle())
                    .border_color(theme.accent_bright())
            })
            .on_drop(cx.listener(
                move |explorer, paths: &ExternalPaths, _window, cx| {
                    cx.stop_propagation();
                    explorer.handle_external_paths_drop_to(paths, drop_dir.clone(), cx);
                },
            ))
        })
        .child(media_box)
        .child(name_el.child(soft_wrap_filename(&entry.name)));

    if grid_size.show_sub_label() {
        tile = tile.child(
            div()
                .w_full()
                .text_center()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(11.0))
                .text_color(theme.text_muted())
                .child(sub_label),
        );
    }

    tile
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_wrap_filename_inserts_break_opportunities() {
        assert_eq!(
            soft_wrap_filename("Orbital_Station_4K.png"),
            "Orbital_\u{200B}Station_\u{200B}4K.\u{200B}png"
        );
        assert_eq!(
            soft_wrap_filename("Antigravity-x64.exe"),
            "Antigravity-\u{200B}x64.\u{200B}exe"
        );
        assert_eq!(soft_wrap_filename("notes."), "notes.");
    }
}
