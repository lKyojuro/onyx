//! "Connect Network Share / Map Drive" modal dialog for SMB/UNC connections.

use crate::components::a11y::{self, ModalSurface};
use crate::components::{ActionButtonProps, fluent_action_button};
use crate::explorer::OnyxExplorer;
use crate::icons::{OnyxGlyph, render_glyph};
use crate::theme::{FONT_LG, FONT_SM, FONT_XS, OnyxTheme, RADIUS_LG, RADIUS_MD, RADIUS_SM};
use gpui_kit::{
    Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    StatefulInteractiveElement, Styled, Subscription, Toggled,
    component::input::{Input, InputContentType, InputState},
    deferred, div,
    prelude::FluentBuilder,
    px,
};

const NETWORK_DIALOG_LAYER: usize = 30;

/// Active UI state for the Connect Network Share / Map Drive modal dialog.
pub(crate) struct NetworkConnectDialogState {
    pub unc_input: Entity<InputState>,
    pub drive_letter: Option<char>,
    pub available_letters: Vec<char>,
    pub username_input: Entity<InputState>,
    pub password_input: Entity<InputState>,
    pub persistent: bool,
    pub connecting: bool,
    pub error_message: Option<String>,
    pub _subs: Vec<Subscription>,
}

impl std::fmt::Debug for NetworkConnectDialogState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkConnectDialogState")
            .field("drive_letter", &self.drive_letter)
            .field("persistent", &self.persistent)
            .field("connecting", &self.connecting)
            .field("has_error", &self.error_message.is_some())
            .finish_non_exhaustive()
    }
}

pub(crate) fn dialog_input_row(
    label: &str,
    hint: Option<&str>,
    field: impl IntoElement,
    theme: OnyxTheme,
) -> impl IntoElement {
    let mut col = div().flex().flex_col().w_full().gap(px(4.0)).child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(FONT_XS)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.text_muted())
                    .child(label.to_string()),
            )
            .children(hint.map(|text| {
                div()
                    .text_size(px(11.0))
                    .text_color(theme.text_muted())
                    .child(text.to_string())
            })),
    );
    col = col.child(
        div()
            .w_full()
            .h(px(34.0))
            .px(px(8.0))
            .rounded(RADIUS_SM)
            .border_1()
            .border_color(theme.border_strong())
            .bg(theme.bg_input())
            .flex()
            .items_center()
            .child(field),
    );
    col
}

/// Renders the deferred Connect Network Share / Map Drive modal when open.
pub fn render_network_connect_dialog(
    view: &OnyxExplorer,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    let state = view.network_connect_dialog.as_ref()?;
    let theme = view.theme;
    let ring = view.modals.ring_for(ModalSurface::NetworkConnect);
    ring.begin();
    let drive_handle = ring.slot();
    let persist_handle = ring.slot();
    let cancel_handle = ring.slot();
    let connect_handle = ring.slot();

    let drive_label = state
        .drive_letter
        .map_or_else(|| "None (UNC only)".to_string(), |c| format!("{c}:"));
    let can_persist = state.drive_letter.is_some();
    let is_persistent = can_persist && state.persistent;
    let connecting = state.connecting;

    let mut card = div()
        .id("network-connect-card")
        .role(Role::Dialog)
        .aria_label("Connect Network Share")
        .w(px(470.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(20.0))
        .rounded(RADIUS_LG)
        .border_1()
        .border_color(theme.border_strong())
        .bg(theme.bg_elevated())
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| {
            cx.stop_propagation();
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(FONT_LG)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_primary())
                        .child("Connect Network Share"),
                )
                .child(
                    div()
                        .id("network-connect-close")
                        .role(Role::Button)
                        .aria_label("Close dialog")
                        .w(px(26.0))
                        .h(px(26.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(RADIUS_SM)
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.bg_hover()))
                        .on_click(cx.listener(|explorer, _, window, cx| {
                            explorer.close_network_connect_dialog(window, cx);
                        }))
                        .child(render_glyph(OnyxGlyph::Close, px(13.0), theme.text_muted())),
                ),
        )
        .child(
            div()
                .text_size(FONT_XS)
                .text_color(theme.text_secondary())
                .child("Enter an SMB/UNC share path (for example \\\\server\\share). Credentials are never saved to config.toml."),
        )
        .child(dialog_input_row(
            "Network path (UNC)",
            Some(r"\\server\share"),
            Input::new(&state.unc_input)
                .appearance(false)
                .w_full()
                .aria_label("Network UNC path")
                .accessibility_id("network-unc-input"),
            theme,
        ))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(FONT_XS)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text_muted())
                        .child("Drive letter (optional)"),
                )
                .child(
                    div()
                        .id("network-drive-letter-cycle")
                        .role(Role::Button)
                        .aria_label(format!("Drive letter: {drive_label}. Click to cycle"))
                        .track_focus(&drive_handle)
                        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .h(px(30.0))
                        .px(px(10.0))
                        .rounded(RADIUS_SM)
                        .border_1()
                        .border_color(theme.border_subtle())
                        .bg(theme.bg_input())
                        .cursor_pointer()
                        .hover(move |s| s.bg(theme.bg_hover()))
                        .on_click(cx.listener(|explorer, _, _, cx| {
                            explorer.cycle_network_dialog_drive_letter(cx);
                        }))
                        .child(
                            div()
                                .text_size(FONT_SM)
                                .text_color(theme.text_primary())
                                .child(drive_label),
                        )
                        .child(render_glyph(
                            OnyxGlyph::ChevronDown,
                            px(12.0),
                            theme.text_muted(),
                        )),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .w_full()
                .gap(px(10.0))
                .child(
                    div().flex_1().min_w(px(0.0)).child(dialog_input_row(
                        "Username (optional)",
                        Some("DOMAIN\\user"),
                        Input::new(&state.username_input)
                            .appearance(false)
                            .w_full()
                            .aria_label("Network username"),
                        theme,
                    )),
                )
                .child(
                    div().flex_1().min_w(px(0.0)).child(dialog_input_row(
                        "Password (optional)",
                        None,
                        Input::new(&state.password_input)
                            .appearance(false)
                            .mask_toggle()
                            .content_type(InputContentType::Password)
                            .w_full()
                            .aria_label("Network password"),
                        theme,
                    )),
                ),
        )
        .child(
            div()
                .id("network-persistent-checkbox")
                .role(Role::CheckBox)
                .aria_label("Reconnect at sign-in (requires a drive letter)")
                .aria_toggled(if is_persistent {
                    Toggled::True
                } else {
                    Toggled::False
                })
                .track_focus(&persist_handle)
                .focus_visible(move |style| a11y::focus_ring_style(theme, style))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(4.0))
                .py(px(4.0))
                .rounded(RADIUS_SM)
                .opacity(if can_persist { 1.0 } else { 0.45 })
                .cursor_pointer()
                .when(can_persist, |el| {
                    el.hover(move |s| s.bg(theme.bg_hover())).on_click(cx.listener(
                        |explorer, _, _, cx| {
                            explorer.toggle_network_dialog_persistent(cx);
                        },
                    ))
                })
                .child(
                    div()
                        .w(px(16.0))
                        .h(px(16.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(RADIUS_SM)
                        .border_1()
                        .border_color(if is_persistent {
                            theme.accent_border()
                        } else {
                            theme.border_strong()
                        })
                        .bg(if is_persistent {
                            theme.accent_effective()
                        } else {
                            theme.bg_input()
                        })
                        .text_size(FONT_XS)
                        .text_color(theme.text_on_accent())
                        .child(if is_persistent { "✓" } else { "" }),
                )
                .child(
                    div()
                        .text_size(FONT_XS)
                        .text_color(theme.text_secondary())
                        .child(if can_persist {
                            "Reconnect at sign-in"
                        } else {
                            "Reconnect at sign-in (select a drive letter)"
                        }),
                ),
        );

    if let Some(err) = state.error_message.as_ref() {
        card = card.child(
            div()
                .id("network-connect-error")
                .role(Role::Alert)
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(RADIUS_MD)
                .border_1()
                .border_color(theme.danger())
                .bg(theme.danger_bg())
                .text_size(FONT_XS)
                .text_color(theme.danger())
                .child(err.clone()),
        );
    }

    card = card.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .pt(px(2.0))
            .child(
                fluent_action_button(
                    ActionButtonProps {
                        id: "network-connect-cancel".into(),
                        glyph: None,
                        trailing_glyph: None,
                        label: Some("Cancel"),
                        active: false,
                        primary: false,
                        danger: false,
                        enabled: !connecting,
                        compact: false,
                        min_width: px(76.0),
                    },
                    theme,
                    cx.listener(|explorer, _, window, cx| {
                        explorer.close_network_connect_dialog(window, cx);
                    }),
                )
                .track_focus(&cancel_handle)
                .focus_visible(move |style| a11y::focus_ring_style(theme, style)),
            )
            .child(
                fluent_action_button(
                    ActionButtonProps {
                        id: "network-connect-submit".into(),
                        glyph: None,
                        trailing_glyph: None,
                        label: Some(if connecting {
                            "Connecting…"
                        } else {
                            "Connect"
                        }),
                        active: false,
                        primary: true,
                        danger: false,
                        enabled: !connecting,
                        compact: false,
                        min_width: px(88.0),
                    },
                    theme,
                    cx.listener(|explorer, _, window, cx| {
                        explorer.submit_network_connect_dialog(window, cx);
                    }),
                )
                .track_focus(&connect_handle)
                .focus_visible(move |style| a11y::focus_ring_style(theme, style)),
            ),
    );

    let overlay = div()
        .id("network-connect-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui_kit::hsla(0.0, 0.0, 0.0, 0.45))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|explorer, _, window, cx| {
                explorer.close_network_connect_dialog(window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|explorer, _, window, cx| {
                explorer.close_network_connect_dialog(window, cx);
                cx.stop_propagation();
            }),
        )
        .child(card);

    Some(deferred(overlay).with_priority(NETWORK_DIALOG_LAYER))
}
