//! Batch Rename modal (`Ctrl+Shift+R`) with live preview, find/replace, prefix/suffix,
//! case transforms, sequential numbering, extension toggle, and cycle-safe execution.

use crate::components::tooltip::with_tooltip;
use crate::components::{ActionButtonProps, fluent_action_button, fluent_chip};
use crate::explorer::OnyxExplorer;
use crate::icons::{OnyxGlyph, render_glyph};
use crate::theme::{FONT_LG, FONT_XS, OnyxTheme, RADIUS_LG, RADIUS_MD, RADIUS_SM};
use gpui_kit::{
    Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    StatefulInteractiveElement, Styled, Subscription, Window,
    component::input::{Input, InputState},
    deferred, div, px,
};
use onyx_operations::{BatchRenamePreviewItem, BatchRenameRule, CaseTransform};
use std::path::PathBuf;

const CARD_WIDTH: f32 = 660.0;
const CARD_HEIGHT: f32 = 590.0;
const BATCH_RENAME_LAYER: usize = 24;

/// Active state for the Batch Rename modal.
pub(crate) struct BatchRenameState {
    pub sources: Vec<PathBuf>,
    pub rule: BatchRenameRule,
    pub preview: Vec<BatchRenamePreviewItem>,
    pub find_input: Entity<InputState>,
    pub replace_input: Entity<InputState>,
    pub prefix_input: Entity<InputState>,
    pub suffix_input: Entity<InputState>,
    pub _subs: Vec<Subscription>,
}

impl std::fmt::Debug for BatchRenameState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BatchRenameState")
            .field("sources_len", &self.sources.len())
            .field("rule", &self.rule)
            .finish_non_exhaustive()
    }
}

fn case_label(case: CaseTransform) -> &'static str {
    match case {
        CaseTransform::Keep => "Keep",
        CaseTransform::Lowercase => "lower",
        CaseTransform::Uppercase => "UPPER",
        CaseTransform::TitleCase => "Title",
    }
}

fn labeled_input(label: &str, entity: &Entity<InputState>, theme: OnyxTheme) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(4.0))
        .child(
            div()
                .text_size(FONT_XS)
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_muted())
                .child(label.to_string()),
        )
        .child(
            div()
                .w_full()
                .h(px(32.0))
                .px(px(8.0))
                .rounded(RADIUS_SM)
                .border_1()
                .border_color(theme.border_subtle())
                .bg(theme.bg_input())
                .flex()
                .items_center()
                .child(Input::new(entity).appearance(false).w_full()),
        )
}

/// Renders the Batch Rename modal when open.
pub fn render_batch_rename_overlay(
    view: &OnyxExplorer,
    window: &Window,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    let state = view.batch_rename.as_ref()?;
    let theme = view.theme;

    let changed_count = state
        .preview
        .iter()
        .filter(|item| item.changed && item.error.is_none())
        .count();
    let has_errors = state.preview.iter().any(|item| item.error.is_some());
    let total_count = state.preview.len();
    let can_apply = changed_count > 0 && !has_errors;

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
            OnyxGlyph::Rename,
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
                        .child("Batch Rename"),
                )
                .child(
                    div()
                        .text_size(FONT_XS)
                        .text_color(theme.text_muted())
                        .child(format!(
                            "Rename {total_count} selected item{} with live conflict checks",
                            if total_count == 1 { "" } else { "s" }
                        )),
                ),
        )
        .child(with_tooltip(
            fluent_action_button(
                ActionButtonProps {
                    id: "batch-rename-close".into(),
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
                cx.listener(|explorer, _, window, cx| explorer.close_batch_rename(window, cx)),
            )
            .aria_label("Close batch rename"),
            "Close",
            Some("Esc"),
            theme,
        ));

    let case_chips = [
        CaseTransform::Keep,
        CaseTransform::Lowercase,
        CaseTransform::Uppercase,
        CaseTransform::TitleCase,
    ]
    .into_iter()
    .map(|case_opt| {
        fluent_chip(
            format!("batch-case-{}", case_label(case_opt)).into(),
            case_label(case_opt),
            state.rule.case_transform == case_opt,
            true,
            theme,
            Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                explorer.set_batch_rename_case(case_opt, cx);
            }))),
        )
    });

    let mut controls_bar = div()
        .flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .w_full();
    for chip in case_chips {
        controls_bar = controls_bar.child(chip);
    }
    controls_bar = controls_bar
        .child(fluent_chip(
            "batch-numbering".into(),
            if state.rule.numbering_start.is_some() {
                "Numbering: 01, 02…"
            } else {
                "Numbering: Off"
            },
            state.rule.numbering_start.is_some(),
            true,
            theme,
            Some(Box::new(cx.listener(|explorer, _, _, cx| {
                explorer.toggle_batch_rename_numbering(cx);
            }))),
        ))
        .child(fluent_chip(
            "batch-include-ext".into(),
            "Include ext",
            state.rule.include_extension,
            true,
            theme,
            Some(Box::new(cx.listener(|explorer, _, _, cx| {
                explorer.toggle_batch_rename_include_ext(cx);
            }))),
        ))
        .child(fluent_chip(
            "batch-case-sensitive".into(),
            "Match case",
            state.rule.case_sensitive,
            true,
            theme,
            Some(Box::new(cx.listener(|explorer, _, _, cx| {
                explorer.toggle_batch_rename_case_sensitive(cx);
            }))),
        ))
        .child(fluent_chip(
            "batch-use-regex".into(),
            "Regex",
            state.rule.use_regex,
            true,
            theme,
            Some(Box::new(cx.listener(|explorer, _, _, cx| {
                explorer.toggle_batch_rename_regex(cx);
            }))),
        ));

    let tokens_bar = [
        ("{date}", "Today's date (YYYY-MM-DD)"),
        ("{mtime}", "File modified date (YYYY-MM-DD)"),
        ("{seq:03}", "Zero-padded 3-digit counter"),
        ("{uuid}", "Deterministic 8-char item ID"),
        ("{parent}", "Parent folder name"),
        ("{name}", "Original item name"),
    ]
    .into_iter()
    .fold(
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(5.0))
            .w_full()
            .child(
                div()
                    .text_size(FONT_XS)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_muted())
                    .child("Tokens:"),
            ),
        |bar, (tok, tip)| {
            bar.child(with_tooltip(
                fluent_chip(
                    format!("batch-tok-{tok}").into(),
                    tok,
                    false,
                    true,
                    theme,
                    Some(Box::new(cx.listener(move |explorer, _, window, cx| {
                        explorer.insert_batch_rename_token(tok, window, cx);
                    }))),
                ),
                tip,
                None,
                theme,
            ))
        },
    );

    let mut preview_list = div()
        .id("batch-rename-preview-list")
        .role(Role::List)
        .aria_label("Rename preview")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .p(px(8.0))
        .gap(px(4.0))
        .rounded(RADIUS_MD)
        .border_1()
        .border_color(theme.border_subtle())
        .bg(theme.bg_base())
        .overflow_y_scroll();

    for (idx, item) in state.preview.iter().enumerate() {
        let new_color = if item.error.is_some() {
            theme.danger()
        } else if item.changed {
            theme.accent_bright()
        } else {
            theme.text_muted()
        };

        let mut row = div()
            .id(("batch-preview-row", idx))
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w_full()
            .px(px(8.0))
            .py(px(5.0))
            .gap(px(2.0))
            .rounded(RADIUS_SM)
            .bg(if item.error.is_some() {
                theme.danger_bg()
            } else if item.changed {
                theme.bg_surface_alt()
            } else {
                gpui_kit::transparent_black()
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(FONT_XS)
                            .text_color(theme.text_secondary())
                            .child(item.old_name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(FONT_XS)
                            .text_color(theme.text_muted())
                            .child("→"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(FONT_XS)
                            .font_weight(if item.changed {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(new_color)
                            .child(item.new_name.clone()),
                    ),
            );

        if let Some(err) = &item.error {
            row = row.child(
                div()
                    .text_size(px(11.0))
                    .text_color(theme.danger())
                    .child(err.clone()),
            );
        }

        preview_list = preview_list.child(row);
    }

    let body = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .p(px(18.0))
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .w_full()
                .child(labeled_input("Find", &state.find_input, theme))
                .child(labeled_input("Replace with", &state.replace_input, theme)),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(10.0))
                .w_full()
                .child(labeled_input("Prefix", &state.prefix_input, theme))
                .child(labeled_input("Suffix", &state.suffix_input, theme)),
        )
        .child(controls_bar)
        .child(tokens_bar)
        .child(preview_list);

    let summary_text = if has_errors {
        "Resolve highlighted conflicts before renaming.".to_string()
    } else {
        format!("{changed_count} of {total_count} item(s) will be renamed")
    };

    let footer = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .w_full()
        .flex_shrink_0()
        .px(px(18.0))
        .py(px(12.0))
        .border_t_1()
        .border_color(theme.border_subtle())
        .child(
            div()
                .text_size(FONT_XS)
                .text_color(if has_errors {
                    theme.danger()
                } else {
                    theme.text_muted()
                })
                .child(summary_text),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(fluent_action_button(
                    ActionButtonProps {
                        id: "batch-rename-cancel".into(),
                        glyph: None,
                        trailing_glyph: None,
                        label: Some("Cancel"),
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: true,
                        compact: false,
                        min_width: px(76.0),
                    },
                    theme,
                    cx.listener(|explorer, _, window, cx| {
                        explorer.close_batch_rename(window, cx);
                    }),
                ))
                .child(fluent_action_button(
                    ActionButtonProps {
                        id: "batch-rename-apply".into(),
                        glyph: Some(OnyxGlyph::Rename),
                        trailing_glyph: None,
                        label: Some("Rename"),
                        active: false,
                        primary: true,
                        danger: false,
                        enabled: can_apply,
                        compact: false,
                        min_width: px(96.0),
                    },
                    theme,
                    cx.listener(|explorer, _, window, cx| {
                        explorer.submit_batch_rename(window, cx);
                    }),
                )),
        );

    let viewport = window.viewport_size();
    let width = f32::from(viewport.width);
    let height = f32::from(viewport.height);
    let card_w = CARD_WIDTH.min((width - 48.0).max(340.0));
    let card_h = CARD_HEIGHT.min((height - 64.0).max(320.0));
    let anim_p = view.ui_anim.modal_progress(std::time::Instant::now());

    let mut card = div()
        .id("batch-rename-card")
        .role(Role::Dialog)
        .aria_label("Batch Rename")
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
        .child(body)
        .child(footer);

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
                .id("batch-rename-backdrop")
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
                        explorer.close_batch_rename(window, cx);
                    }),
                )
                .child(card),
        )
        .with_priority(BATCH_RENAME_LAYER),
    )
}
