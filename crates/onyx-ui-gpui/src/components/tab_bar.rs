//! Custom Windows 11 titlebar + seamless tab strip matching `tab_bar.slint`.

use crate::components::animations::{ClosingTabAnim, ease_out_cubic};
use crate::components::tooltip::with_tooltip;
use crate::components::{FluentButtonProps, fluent_button};
use crate::explorer::{OnyxExplorer, PaneId};
use crate::icons::{OnyxGlyph, render_glyph};
use crate::theme::{FONT_SM, FONT_XS, OnyxTheme, RADIUS_PILL};
use gpui_kit::{
    Context, ExternalPaths, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, Orientation, ParentElement, Role, StatefulInteractiveElement, Styled, Window,
    WindowControlArea, div, px,
};
use std::time::Instant;

/// Horizontal pointer movement in pixels before a tab press enters drag-reorder mode.
pub(crate) const TAB_DRAG_THRESHOLD_PX: f32 = 6.0;

/// Active pointer drag state for reordering a tab within a strip or across split panes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TabDragState {
    pub tab_id: u64,
    pub source_pane: PaneId,
    pub origin_index: usize,
    pub title: String,
    pub start_x: f32,
    pub start_y: f32,
    pub current_x: f32,
    pub current_y: f32,
    pub hover_drop_pane: Option<PaneId>,
    pub active: bool,
}

/// Computes the target slot index for a dragged tab inside an arbitrary horizontal
/// tab strip starting at `strip_left` with `strip_width`.
///
/// Uses a 25% neighbor-interior hysteresis threshold so reordering feels smooth
/// without oscillating across slot boundaries.
#[must_use]
pub(crate) fn compute_tab_drag_target_in_strip(
    current_idx: usize,
    tab_count: usize,
    pointer_x: f32,
    strip_left: f32,
    strip_width: f32,
    min_tab_w: f32,
    max_tab_w: f32,
) -> usize {
    if tab_count <= 1 || current_idx >= tab_count {
        return current_idx.min(tab_count.saturating_sub(1));
    }

    let avail_w = strip_width.max(min_tab_w);
    let slot_w = (avail_w / tab_count as f32).clamp(min_tab_w, max_tab_w);

    let move_right_at = strip_left + (current_idx as f32 + 1.25) * slot_w;
    let move_left_at = strip_left + (current_idx as f32 - 0.25) * slot_w;

    if current_idx + 1 < tab_count && pointer_x > move_right_at {
        let raw = ((pointer_x - strip_left - 0.25 * slot_w) / slot_w).floor() as isize;
        let max_idx = tab_count - 1;
        usize::try_from(raw)
            .unwrap_or(max_idx)
            .clamp(current_idx + 1, max_idx)
    } else if current_idx > 0 && pointer_x < move_left_at {
        let raw = ((pointer_x - strip_left + 0.25 * slot_w) / slot_w).floor() as isize;
        usize::try_from(raw).unwrap_or(0).min(current_idx - 1)
    } else {
        current_idx
    }
}

/// Computes the target slot index for a dragged tab inside the full-width top strip.
#[must_use]
pub(crate) fn compute_tab_drag_target(
    current_idx: usize,
    tab_count: usize,
    pointer_x: f32,
    viewport_w: f32,
) -> usize {
    const STRIP_LEFT_PX: f32 = 8.0;
    const RESERVED_RIGHT_PX: f32 = 228.0;
    let avail_w = (viewport_w - STRIP_LEFT_PX - RESERVED_RIGHT_PX).max(110.0);
    compute_tab_drag_target_in_strip(
        current_idx,
        tab_count,
        pointer_x,
        STRIP_LEFT_PX,
        avail_w,
        110.0,
        236.0,
    )
}

/// Renders the 40px Win11-style custom titlebar with tabs, quick toggles, and native window controls.
pub fn render_tab_bar(
    view: &OnyxExplorer,
    window: &Window,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let theme = view.theme;
    let tabs = view.tabs.tabs();
    let active_idx = view.tabs.active_index();
    let tab_count = tabs.len();
    let is_maximized = window.is_maximized();
    let anim_now = Instant::now();

    let sidebar_toggle_btn = with_tooltip(
        fluent_button(
            FluentButtonProps {
                id: "tabbar-sidebar-toggle".into(),
                glyph: Some(OnyxGlyph::PanelLeft),
                label: None,
                active: view.sidebar_visible,
                enabled: true,
                compact: true,
                min_width: px(28.0),
            },
            theme,
            cx.listener(|explorer, _, _, cx| explorer.toggle_sidebar(cx)),
        )
        .aria_label("Toggle sidebar")
        .aria_keyshortcuts("Ctrl+B"),
        "Toggle sidebar",
        Some("Ctrl+B"),
        theme,
    );

    let mut tab_strip = div()
        .id("win11-tab-strip")
        .role(Role::TabList)
        .aria_label("Folder tabs")
        .aria_orientation(Orientation::Horizontal)
        .flex()
        .flex_row()
        .items_center()
        .flex_1()
        .min_w(px(0.0))
        .h_full()
        .pl(px(10.0))
        .gap(px(4.0))
        .child(div().mr(px(4.0)).child(sidebar_toggle_btn));

    if view.dual_pane {
        let dual_sidebar_toggle = with_tooltip(
            fluent_button(
                FluentButtonProps {
                    id: "tabbar-sidebar-toggle".into(),
                    glyph: Some(OnyxGlyph::PanelLeft),
                    label: None,
                    active: view.sidebar_visible,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, _, cx| explorer.toggle_sidebar(cx)),
            )
            .aria_label("Toggle sidebar")
            .aria_keyshortcuts("Ctrl+B"),
            "Toggle sidebar",
            Some("Ctrl+B"),
            theme,
        );
        tab_strip = div()
            .id("win11-tab-strip")
            .role(Role::Toolbar)
            .aria_label("Split view workspace controls")
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .pl(px(10.0))
            .gap(px(6.0))
            .child(dual_sidebar_toggle)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(26.0))
                    .px(px(10.0))
                    .gap(px(6.0))
                    .rounded(RADIUS_PILL)
                    .bg(theme.glass_pill_active_fill())
                    .border_1()
                    .border_color(theme.glass_pill_border())
                    .child(render_glyph(
                        OnyxGlyph::Columns,
                        px(12.0),
                        theme.text_primary(),
                    ))
                    .child(
                        div()
                            .text_size(FONT_XS)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.text_primary())
                            .child("Split View"),
                    ),
            )
            .child(with_tooltip(
                fluent_button(
                    FluentButtonProps {
                        id: "titlebar-swap-panes".into(),
                        glyph: Some(OnyxGlyph::SwapHorizontal),
                        label: Some("Swap"),
                        active: false,
                        enabled: true,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.swap_panes(cx)),
                )
                .aria_label("Swap left and right panes"),
                "Swap left and right panes",
                Some("Ctrl+Shift+S"),
                theme,
            ))
            .child(with_tooltip(
                fluent_button(
                    FluentButtonProps {
                        id: "titlebar-exit-split".into(),
                        glyph: Some(OnyxGlyph::Close),
                        label: Some("Exit Split"),
                        active: false,
                        enabled: true,
                        compact: true,
                        min_width: px(28.0),
                    },
                    theme,
                    cx.listener(|explorer, _, _, cx| explorer.toggle_dual_pane(cx)),
                )
                .aria_label("Exit split view"),
                "Exit split view",
                Some("F3"),
                theme,
            ))
            .child(
                div()
                    .id("titlebar-drag-spacer")
                    .flex_1()
                    .min_w(px(32.0))
                    .h_full()
                    .window_control_area(WindowControlArea::Drag)
                    .on_click(|ev, window, _| {
                        if ev.click_count() >= 2 {
                            window.zoom_window();
                        }
                    }),
            );
    } else {
        for (idx, tab) in tabs.iter().enumerate() {
            for closing in &view.ui_anim.closing_tabs {
                if closing.slot_index == idx && !closing.is_finished(anim_now) {
                    tab_strip = tab_strip.child(render_closing_tab_slot(closing, anim_now, theme));
                }
            }
            let is_active = idx == active_idx;
            let is_dragging = view.tab_drag.as_ref().is_some_and(|d| {
                d.active && d.source_pane == PaneId::Primary && d.tab_id == tab.id
            });
            let tab_id = tab.id;
            let drop_path = tab.path.clone();
            let external_drop_path = tab.path.clone();
            let is_drop_hover = view.drag_hover_is(&tab.path);
            let title = if tab.title.is_empty() {
                "New Tab".to_string()
            } else {
                tab.title.clone()
            };
            let drag_title = title.clone();

            let mut tab_card = div()
                .id(("win11-tab", tab_id))
                .role(Role::Tab)
                .aria_label(title.clone())
                .aria_selected(is_active)
                .aria_position_in_set(idx + 1)
                .aria_size_of_set(tab_count)
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .flex_1()
                .min_w(px(110.0))
                .max_w(px(236.0))
                .h(px(28.0))
                .px(px(12.0))
                .gap(px(6.0))
                .rounded(RADIUS_PILL)
                .border_1()
                .border_color(if is_dragging {
                    theme.accent_bright()
                } else if is_active {
                    theme.glass_pill_border()
                } else {
                    gpui_kit::transparent_black()
                })
                .cursor_pointer()
                .bg(if is_dragging {
                    gpui_kit::solid_background(theme.bg_elevated())
                } else if is_active {
                    theme.glass_pill_active_fill()
                } else {
                    gpui_kit::solid_background(gpui_kit::transparent_black())
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |explorer, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        explorer.switch_tab(tab_id, cx);
                        explorer.begin_tab_drag(
                            PaneId::Primary,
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
                        explorer.close_tab(Some(tab_id), cx);
                    }),
                )
                .on_mouse_move(cx.listener(move |explorer, _, _, cx| {
                    if explorer.tab_drag.is_none() {
                        explorer.set_drop_hover(
                            crate::components::drag_drop::DropTarget::Directory(drop_path.clone()),
                            cx,
                        );
                    }
                }))
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style
                        .bg(theme.accent_subtle())
                        .border_1()
                        .border_color(theme.accent_bright())
                })
                .on_drop(
                    cx.listener(move |explorer, paths: &ExternalPaths, _window, cx| {
                        cx.stop_propagation();
                        explorer.handle_external_paths_drop_to(
                            paths,
                            external_drop_path.clone(),
                            cx,
                        );
                    }),
                );

            if is_dragging {
                tab_card = tab_card.opacity(0.45).shadow_sm();
            } else if !is_active {
                tab_card = tab_card
                    .hover(move |s| s.bg(theme.bg_hover()).text_color(theme.text_primary()));
            }

            if is_drop_hover {
                // Drop target highlight while an internal drag hovers this tab.
                tab_card = tab_card
                    .bg(theme.accent_subtle())
                    .border_1()
                    .border_color(theme.accent_bright());
            }

            tab_card = tab_card.child(render_glyph(
                OnyxGlyph::Folder,
                px(13.0),
                theme.sidebar_folder_tint(is_active),
            ));

            let mut title_el = div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_SM)
                .text_color(if is_active {
                    theme.text_primary()
                } else {
                    theme.text_secondary()
                });
            if is_active {
                title_el = title_el.font_weight(FontWeight::MEDIUM);
            }
            tab_card = tab_card.child(title_el.child(title.clone()));

            // Close tab button
            tab_card = tab_card.child(with_tooltip(
                div()
                    .id(("tab-close", tab_id))
                    .role(Role::Button)
                    .aria_label(format!("Close tab {title}"))
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(16.0))
                    .h(px(16.0))
                    .rounded_full()
                    .opacity(if is_active { 0.85 } else { 0.55 })
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme.bg_pressed()).opacity(1.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |explorer, _, _, cx| {
                        cx.stop_propagation();
                        explorer.close_tab(Some(tab_id), cx);
                    }))
                    .child(render_glyph(OnyxGlyph::Close, px(10.0), theme.text_muted())),
                "Close tab",
                Some("Ctrl+W"),
                theme,
            ));

            let mut tab_slot = div()
                .flex()
                .flex_row()
                .items_center()
                .overflow_hidden()
                .h_full();
            if let Some(open_f) = view.ui_anim.opening_factor(tab_id, anim_now) {
                tab_slot = tab_slot
                    .w(px(36.0 + 144.0 * open_f))
                    .max_w(px(238.0))
                    .opacity(0.25 + 0.75 * open_f);
            } else {
                tab_slot = tab_slot.flex_1().min_w(px(110.0)).max_w(px(238.0));
            }
            tab_slot = tab_slot.child(tab_card);

            tab_strip = tab_strip.child(tab_slot);
        }

        for closing in &view.ui_anim.closing_tabs {
            if closing.slot_index >= tab_count && !closing.is_finished(anim_now) {
                tab_strip = tab_strip.child(render_closing_tab_slot(closing, anim_now, theme));
            }
        }

        // New tab '+' circular glass pill sitting right next to the last tab
        tab_strip = tab_strip
            .child(
                div()
                    .flex()
                    .items_center()
                    .h_full()
                    .pl(px(2.0))
                    .child(with_tooltip(
                        div()
                            .id("new-tab-btn")
                            .role(Role::Button)
                            .aria_label("New tab")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(28.0))
                            .h(px(28.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .border_1()
                            .border_color(theme.border_subtle())
                            .bg(theme.glass_surface_bg())
                            .text_color(theme.text_secondary())
                            .cursor_pointer()
                            .hover(move |s| {
                                s.bg(theme.bg_hover())
                                    .border_color(theme.border_strong())
                                    .text_color(theme.text_primary())
                            })
                            .active(move |s| s.bg(theme.bg_pressed()))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|explorer, _, _, cx| explorer.new_tab(cx)))
                            .child(render_glyph(
                                OnyxGlyph::Plus,
                                px(13.0),
                                theme.text_secondary(),
                            )),
                        "New tab",
                        Some("Ctrl+T"),
                        theme,
                    )),
            )
            // Native Windows 11 draggable caption area filling remaining titlebar width
            .child(
                div()
                    .id("titlebar-drag-spacer")
                    .flex_1()
                    .min_w(px(32.0))
                    .h_full()
                    .window_control_area(WindowControlArea::Drag)
                    .on_click(|ev, window, _| {
                        if ev.click_count() >= 2 {
                            window.zoom_window();
                        }
                    }),
            );
    }

    // Settings button right before native Win11 window buttons (view/theme toggles live in Toolbar)
    let quick_controls = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(px(4.0))
        .pr(px(6.0))
        .child(with_tooltip(
            fluent_button(
                FluentButtonProps {
                    id: "open-settings-btn".into(),
                    glyph: Some(OnyxGlyph::Settings),
                    label: None,
                    active: view.settings_open,
                    enabled: true,
                    compact: true,
                    min_width: px(28.0),
                },
                theme,
                cx.listener(|explorer, _, window, cx| explorer.open_settings(window, cx)),
            )
            .aria_label("Open settings")
            .aria_keyshortcuts("Ctrl+,"),
            "Settings",
            Some("Ctrl+,"),
            theme,
        ));

    // Native Windows 11 window control buttons (`WindowControlArea::Min/Max/Close`)
    // with direct GPUI click fallbacks so maximized corner/edge clicks always register on click 1.
    let window_controls = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .h_full()
        .child(
            win_control_btn(
                "win-min",
                "Minimize",
                OnyxGlyph::WindowMinimize,
                WindowControlArea::Min,
                false,
                theme,
            )
            .on_click(|_, window, _| {
                window.minimize_window();
            }),
        )
        .child(
            win_control_btn(
                "win-max",
                if is_maximized { "Restore" } else { "Maximize" },
                if is_maximized {
                    OnyxGlyph::WindowRestore
                } else {
                    OnyxGlyph::WindowMaximize
                },
                WindowControlArea::Max,
                false,
                theme,
            )
            .on_click(|_, window, _| {
                window.zoom_window();
            }),
        )
        .child(
            win_control_btn(
                "win-close",
                "Close",
                OnyxGlyph::Close,
                WindowControlArea::Close,
                true,
                theme,
            )
            .on_click(cx.listener(|explorer, _, window, cx| {
                explorer.request_window_close(window, cx);
            })),
        );

    div()
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .h(px(44.0))
        .flex_shrink_0()
        .bg(theme.bg_tab_strip_fill())
        // Bottom hairline separating tab bar from NavBar below
        .child(
            div()
                .absolute()
                .bottom(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .h(px(1.0))
                .bg(theme.border_subtle()),
        )
        .child(tab_strip)
        .child(quick_controls)
        .child(window_controls)
}

fn win_control_btn(
    id: &'static str,
    label: &'static str,
    glyph: OnyxGlyph,
    area: WindowControlArea,
    is_close: bool,
    theme: OnyxTheme,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .items_center()
        .justify_center()
        .w(px(46.0))
        .h_full()
        .flex_shrink_0()
        .window_control_area(area)
        .text_color(theme.text_secondary())
        .hover(move |s| {
            if is_close {
                s.bg(gpui_kit::rgb(0xc42b1c))
                    .text_color(gpui_kit::rgb(0xffffff))
            } else {
                s.bg(theme.bg_hover()).text_color(theme.text_primary())
            }
        })
        .active(move |s| {
            if is_close {
                s.bg(gpui_kit::rgb(0xb22416))
                    .text_color(gpui_kit::rgb(0xffffff))
            } else {
                s.bg(theme.bg_pressed())
            }
        })
        .child(render_glyph(glyph, px(13.0), theme.text_secondary()))
}

fn render_closing_tab_slot(
    anim: &ClosingTabAnim,
    now: Instant,
    theme: OnyxTheme,
) -> impl IntoElement {
    let eased = ease_out_cubic(anim.progress(now));
    let width = (180.0 * (1.0 - eased)).max(0.0);
    let opacity = (1.0 - eased).max(0.0);
    let card_bg = if anim.is_active {
        theme.glass_pill_active_fill()
    } else {
        gpui_kit::solid_background(theme.bg_tab_strip())
    };

    div()
        .id(("win11-tab-closing", anim.tab_id))
        .flex()
        .flex_row()
        .items_center()
        .w(px(width))
        .h_full()
        .flex_shrink_0()
        .overflow_hidden()
        .opacity(opacity)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .w_full()
                .h(px(28.0))
                .px(px(12.0))
                .rounded(RADIUS_PILL)
                .bg(card_bg)
                .border_1()
                .border_color(if anim.is_active {
                    theme.glass_pill_border()
                } else {
                    gpui_kit::transparent_black()
                })
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_SM)
                .text_color(theme.text_secondary())
                .child(anim.title.clone()),
        )
}

/// Floating pill preview following the cursor while a tab is being dragged.
pub fn render_tab_drag_ghost(view: &OnyxExplorer) -> Option<impl IntoElement> {
    let drag = view.tab_drag.as_ref().filter(|d| d.active)?;
    let theme = view.theme;
    let label = if drag.title.is_empty() {
        "Tab"
    } else {
        drag.title.as_str()
    };
    let moving_across = drag
        .hover_drop_pane
        .is_some_and(|target| target != drag.source_pane);
    let hint = match drag.hover_drop_pane {
        Some(PaneId::Primary) if moving_across => Some("Move to Left pane"),
        Some(PaneId::Secondary) if moving_across => Some("Move to Right pane"),
        _ => None,
    };

    let mut pill = div()
        .id("tab-drag-ghost")
        .absolute()
        .left(px((drag.current_x - 64.0).max(8.0)))
        .top(px((drag.current_y - 16.0).max(4.0)))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .px(px(10.0))
        .py(px(5.0))
        .max_w(px(220.0))
        .rounded(RADIUS_PILL)
        .bg(theme.bg_elevated())
        .border_1()
        .border_color(theme.glass_pill_border())
        .shadow_md()
        .child(render_glyph(
            OnyxGlyph::Folder,
            px(13.0),
            theme.sidebar_folder_tint(true),
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_SM)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary())
                .child(label.to_string()),
        );

    if let Some(badge) = hint {
        pill = pill.child(
            div()
                .flex_shrink_0()
                .px(px(6.0))
                .py(px(1.5))
                .rounded(RADIUS_PILL)
                .bg(theme.accent_subtle())
                .text_size(FONT_XS)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.accent_bright())
                .child(badge),
        );
    }

    Some(pill)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_tab_drag_target_reorders_with_hysteresis_and_clamping() {
        // With 3 tabs in a 900px viewport: avail = 900 - 8 - 228 = 664, slot_w = 221.33px
        // Tab 0 covers [8 .. 229.33], Tab 1 covers [229.33 .. 450.66], Tab 2 covers [450.66 .. 672]
        assert_eq!(compute_tab_drag_target(0, 3, 180.0, 900.0), 0);
        // Just inside tab 1 (< 25% past boundary) stays at 0 due to hysteresis
        assert_eq!(compute_tab_drag_target(0, 3, 240.0, 900.0), 0);
        // Past 25% into tab 1 (~285px) moves right to index 1
        assert_eq!(compute_tab_drag_target(0, 3, 300.0, 900.0), 1);
        // Far right clamps to last index (2)
        assert_eq!(compute_tab_drag_target(0, 3, 800.0, 900.0), 2);
        // Moving left from index 2 back into index 0's interior moves to index 0
        assert_eq!(compute_tab_drag_target(2, 3, 120.0, 900.0), 0);
        // Single tab stays at index 0
        assert_eq!(compute_tab_drag_target(0, 1, 500.0, 900.0), 0);
    }

    #[test]
    fn compute_tab_drag_target_in_strip_handles_narrow_split_panes() {
        // Right split pane strip starting at x = 620, width = 300, 3 tabs -> slot_w = 100
        assert_eq!(
            compute_tab_drag_target_in_strip(0, 3, 730.0, 620.0, 300.0, 64.0, 168.0),
            0
        );
        assert_eq!(
            compute_tab_drag_target_in_strip(0, 3, 760.0, 620.0, 300.0, 64.0, 168.0),
            1
        );
        assert_eq!(
            compute_tab_drag_target_in_strip(2, 3, 640.0, 620.0, 300.0, 64.0, 168.0),
            0
        );
    }
}
