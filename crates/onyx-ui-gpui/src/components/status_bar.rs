//! Status bar matching `status_bar.slint` + animated 7x7 Amber LED Dot-Matrix Pill.

use crate::components::a11y;
use crate::components::vertical_divider;
use crate::explorer::OnyxExplorer;
use crate::icons::{OnyxGlyph, render_glyph};
use crate::led_pill::render_led_status_pill;
use crate::theme::{FONT_XS, RADIUS_PILL};
use gpui_kit::{
    Context, FontWeight, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement, Styled, div, px,
};
use onyx_core::{format_bytes, normalize_display_path};

/// Renders the 30px bottom status bar with counts, selection info, path, mode badges, and LED pill.
pub fn render_status_bar(view: &OnyxExplorer, cx: &mut Context<OnyxExplorer>) -> impl IntoElement {
    let theme = view.theme;
    let active = view.active_pane_state();
    let count = active.entries.len();
    let in_recycle_bin = view.is_recycle_bin_mode();
    let items_text = match (count, in_recycle_bin) {
        (1, false) => "1 item".to_string(),
        (1, true) => "1 item in the Recycle Bin".to_string(),
        (count, false) => format!("{count} items"),
        (count, true) => format!("{count} items in the Recycle Bin"),
    };

    let selected_count = active.selected_indices.len();
    let selection_text = if selected_count == 0 {
        None
    } else if selected_count == 1 {
        active
            .selected_indices
            .iter()
            .next()
            .and_then(|&idx| active.entries.get(idx))
            .map(|entry| {
                let (size_label, _) = view.entry_size_info_for(view.active_pane, entry);
                if size_label.is_empty() {
                    "1 selected".to_string()
                } else {
                    format!("1 selected · {size_label}")
                }
            })
    } else {
        let mut total_bytes: u64 = 0;
        let mut has_size = false;
        for &idx in active.selected_indices {
            if let Some(entry) = active.entries.get(idx) {
                if entry.is_dir() {
                    if let Some(cached) = view.folder_sizes.get(&entry.path) {
                        total_bytes = total_bytes.saturating_add(cached.total_bytes);
                        has_size = true;
                    }
                } else {
                    total_bytes = total_bytes.saturating_add(entry.size);
                    has_size = true;
                }
            }
        }
        if has_size {
            Some(format!(
                "{selected_count} selected · {}",
                format_bytes(total_bytes)
            ))
        } else {
            Some(format!("{selected_count} selected"))
        }
    };

    let display_path = view.pane_location_label(view.active_pane);
    let search_status = view.search_status_label();

    // One spoken sentence for the whole bar: counts, selection, path and modes.
    let summary = format!(
        "{items_text}, {}, {display_path}, {} view{}",
        selection_text.as_deref().unwrap_or("nothing selected"),
        a11y::view_mode_label(view.pane_view_mode(view.active_pane)),
        if view.dual_pane { ", dual pane" } else { "" },
    );

    let mut left_group = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(8.0))
        .child(
            div()
                .flex_shrink_0()
                .text_size(FONT_XS)
                .text_color(theme.text_secondary())
                .child(items_text),
        );

    if let Some(sel) = selection_text {
        let calm_dark = theme.dark_mode && !theme.is_celestial();
        left_group = left_group.child(vertical_divider(theme, px(12.0))).child(
            div()
                .flex_shrink_0()
                .text_size(FONT_XS)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if calm_dark {
                    theme.text_primary()
                } else {
                    theme.accent_bright()
                })
                .child(sel),
        );
    }

    // A recycled item still has the location it would be restored to.
    if let Some(original) = view.selected_recycle_original() {
        left_group = left_group.child(vertical_divider(theme, px(12.0))).child(
            div()
                .flex_shrink_0()
                .max_w(px(320.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_XS)
                .text_color(theme.text_secondary())
                .child(format!("Deleted from {}", normalize_display_path(original))),
        );
    }

    if let Some(git) = view.pane_git_status(view.active_pane) {
        let dirty_suffix = if git.dirty_count > 0 {
            format!(" · {}", git.dirty_count)
        } else {
            String::new()
        };
        left_group = left_group.child(vertical_divider(theme, px(12.0))).child(
            div()
                .id("status-git-branch")
                .flex()
                .flex_row()
                .items_center()
                .flex_shrink_0()
                .max_w(px(210.0))
                .h(px(20.0))
                .px(px(7.0))
                .gap(px(4.0))
                .rounded(RADIUS_PILL)
                .border_1()
                .border_color(if git.dirty_count > 0 {
                    theme.accent_border()
                } else {
                    theme.border_subtle()
                })
                .bg(if git.dirty_count > 0 {
                    theme.accent_subtle()
                } else {
                    theme.bg_badge()
                })
                .child(render_glyph(
                    OnyxGlyph::GitBranch,
                    px(11.0),
                    if git.dirty_count > 0 {
                        theme.accent_bright()
                    } else {
                        theme.text_secondary()
                    },
                ))
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if git.dirty_count > 0 {
                            theme.text_primary()
                        } else {
                            theme.text_secondary()
                        })
                        .child(format!("{}{dirty_suffix}", git.branch)),
                ),
        );
    }

    if !display_path.is_empty() {
        left_group = left_group.child(vertical_divider(theme, px(12.0))).child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_XS)
                .text_color(theme.text_muted())
                .child(display_path),
        );
    }

    let mut right_group = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(px(6.0));

    if let Some(msg) = view.status_message.as_deref()
        && !msg.is_empty()
    {
        right_group = right_group.child(
            div()
                .max_w(px(340.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_XS)
                .text_color(theme.text_secondary())
                .child(msg.to_string()),
        );
    }

    if let Some(search) = search_status {
        right_group = right_group.child(
            div()
                .text_size(FONT_XS)
                .text_color(theme.text_secondary())
                .child(search),
        );
    }

    let activity_active = view.is_activity_active();
    let led_frame = if activity_active && !cx.reduce_motion() {
        static LED_EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let epoch = *LED_EPOCH.get_or_init(std::time::Instant::now);
        (epoch.elapsed().as_millis() / 65) as usize
    } else {
        0
    };
    right_group = right_group.child(render_led_status_pill(
        &view.led_label(),
        led_frame,
        activity_active,
        theme,
    ));

    div()
        .id("onyx-status-bar")
        .role(Role::Status)
        .aria_label(summary)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .h(px(32.0))
        .flex_shrink_0()
        .pl(px(16.0))
        .pr(px(12.0))
        .gap(px(8.0))
        .bg(theme.bg_status_bar_fill())
        .border_t_1()
        .border_color(theme.border_subtle())
        .child(left_group)
        .child(right_group)
}
