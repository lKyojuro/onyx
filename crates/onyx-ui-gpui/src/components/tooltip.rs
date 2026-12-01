//! Consistent Fluent hover tooltips for icon-only buttons and dense controls.

use crate::theme::{FONT_XS, OnyxTheme, RADIUS_SM};
use gpui_kit::{
    AnyView, App, AppContext, Context, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};

/// Floating Fluent tooltip pill rendered on hover for icon-only controls.
pub(crate) struct OnyxTooltip {
    label: SharedString,
    shortcut: Option<SharedString>,
    theme: OnyxTheme,
}

impl Render for OnyxTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut pill = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(4.0))
            .rounded(RADIUS_SM)
            .bg(self.theme.bg_elevated())
            .border_1()
            .border_color(self.theme.border_strong())
            .shadow_md()
            .text_size(FONT_XS)
            .text_color(self.theme.text_primary())
            .child(self.label.clone());

        if let Some(shortcut) = &self.shortcut {
            pill = pill.child(
                div()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(3.0))
                    .bg(self.theme.bg_badge())
                    .border_1()
                    .border_color(self.theme.border_subtle())
                    .text_size(px(10.0))
                    .text_color(self.theme.text_muted())
                    .child(shortcut.clone()),
            );
        }

        div().pl(px(2.0)).pt(px(4.0)).child(pill)
    }
}

/// Attaches a themed hover tooltip with an optional keyboard shortcut badge.
pub(crate) fn with_tooltip<E: StatefulInteractiveElement>(
    element: E,
    label: impl Into<SharedString>,
    shortcut: Option<&'static str>,
    theme: OnyxTheme,
) -> E {
    let label: SharedString = label.into();
    let shortcut = shortcut.map(SharedString::from);
    element.tooltip(move |_window, cx: &mut App| -> AnyView {
        let label = label.clone();
        let shortcut = shortcut.clone();
        cx.new(move |_| OnyxTooltip {
            label,
            shortcut,
            theme,
        })
        .into()
    })
}
