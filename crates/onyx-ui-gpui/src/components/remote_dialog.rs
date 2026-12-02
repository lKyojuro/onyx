//! Connect Remote Server (FTP / SFTP) modal dialog (`ftp://` and `sftp://`).

use crate::components::a11y::{self, ModalSurface};
use crate::components::network_dialog::dialog_input_row;
use crate::components::{ActionButtonProps, fluent_action_button};
use crate::explorer::OnyxExplorer;
use crate::icons::{OnyxGlyph, render_glyph};
use crate::theme::{FONT_LG, FONT_SM, FONT_XS, OnyxTheme, RADIUS_LG, RADIUS_MD, RADIUS_SM};
use gpui_kit::{
    Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    StatefulInteractiveElement, Styled, Subscription, Toggled,
    component::input::{Input, InputContentType, InputState},
    deferred, div, px,
};
use onyx_core::RemoteProtocol;

const REMOTE_DIALOG_LAYER: usize = 30;

/// Live state for the Connect Remote Server (FTP / SFTP) modal overlay.
pub struct RemoteConnectDialogState {
    pub protocol: RemoteProtocol,
    pub name_input: Entity<InputState>,
    pub host_input: Entity<InputState>,
    pub port_input: Entity<InputState>,
    pub initial_path_input: Entity<InputState>,
    pub username_input: Entity<InputState>,
    pub password_input: Entity<InputState>,
    pub key_path_input: Entity<InputState>,
    pub save_profile: bool,
    pub connecting: bool,
    pub error_message: Option<String>,
    pub _subscriptions: Vec<Subscription>,
}

/// Renders the deferred Connect Remote Server (FTP / SFTP) dialog when open.
pub fn render_remote_connect_dialog(
    view: &OnyxExplorer,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    let state = view.remote_connect_dialog.as_ref()?;
    let theme = view.theme;
    let ring = view.modals.ring_for(ModalSurface::RemoteConnect);
    ring.begin();
    let ftp_handle = ring.slot();
    let sftp_handle = ring.slot();
    let save_handle = ring.slot();
    let cancel_handle = ring.slot();
    let connect_handle = ring.slot();

    let connecting = state.connecting;
    let is_ftp = state.protocol == RemoteProtocol::Ftp;
    let is_sftp = state.protocol == RemoteProtocol::Sftp;
    let save_profile = state.save_profile;

    let mut card = div()
        .id("remote-connect-card")
        .role(Role::Dialog)
        .aria_label("Connect Remote Server (FTP / SFTP)")
        .w(px(500.0))
        .flex()
        .flex_col()
        .gap(px(11.0))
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
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(render_glyph(
                            OnyxGlyph::Globe,
                            px(16.0),
                            theme.accent_effective(),
                        ))
                        .child(
                            div()
                                .text_size(FONT_LG)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.text_primary())
                                .child("Connect Remote Server"),
                        ),
                )
                .child(
                    div()
                        .id("remote-connect-close")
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
                            explorer.close_remote_connect_dialog(window, cx);
                        }))
                        .child(render_glyph(OnyxGlyph::Close, px(13.0), theme.text_muted())),
                ),
        )
        .child(
            div()
                .text_size(FONT_XS)
                .text_color(theme.text_secondary())
                .child(if is_sftp {
                    "SFTP uses Windows OpenSSH key/agent authentication. Passwords and secrets are never written to config.toml."
                } else {
                    "Connect directly to an FTP server. Passwords stay in session memory and are never written to config.toml."
                }),
        )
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
                        .child("Protocol"),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            protocol_chip(
                                "remote-proto-ftp",
                                "FTP (port 21)",
                                is_ftp,
                                ftp_handle,
                                theme,
                            )
                            .on_click(cx.listener(|explorer, _, window, cx| {
                                explorer.set_remote_dialog_protocol(RemoteProtocol::Ftp, window, cx);
                            })),
                        )
                        .child(
                            protocol_chip(
                                "remote-proto-sftp",
                                "SFTP / SSH (port 22)",
                                is_sftp,
                                sftp_handle,
                                theme,
                            )
                            .on_click(cx.listener(|explorer, _, window, cx| {
                                explorer.set_remote_dialog_protocol(
                                    RemoteProtocol::Sftp,
                                    window,
                                    cx,
                                );
                            })),
                        ),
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
                        "Host / IP",
                        Some("files.example.com"),
                        Input::new(&state.host_input)
                            .appearance(false)
                            .w_full()
                            .aria_label("Remote host")
                            .accessibility_id("remote-host-input"),
                        theme,
                    )),
                )
                .child(
                    div().w(px(96.0)).flex_shrink_0().child(dialog_input_row(
                        "Port",
                        None,
                        Input::new(&state.port_input)
                            .appearance(false)
                            .w_full()
                            .aria_label("Remote port")
                            .accessibility_id("remote-port-input"),
                        theme,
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
                        "Initial path",
                        Some("/"),
                        Input::new(&state.initial_path_input)
                            .appearance(false)
                            .w_full()
                            .aria_label("Remote initial path"),
                        theme,
                    )),
                )
                .child(
                    div().flex_1().min_w(px(0.0)).child(dialog_input_row(
                        "Display name (optional)",
                        None,
                        Input::new(&state.name_input)
                            .appearance(false)
                            .w_full()
                            .aria_label("Remote connection name"),
                        theme,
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
                        if is_sftp {
                            "Username"
                        } else {
                            "Username (optional)"
                        },
                        Some(if is_ftp { "anonymous" } else { "deploy" }),
                        Input::new(&state.username_input)
                            .appearance(false)
                            .w_full()
                            .aria_label("Remote username"),
                        theme,
                    )),
                )
                .child(if is_ftp {
                    div().flex_1().min_w(px(0.0)).child(dialog_input_row(
                        "Password (session only)",
                        None,
                        Input::new(&state.password_input)
                            .appearance(false)
                            .mask_toggle()
                            .content_type(InputContentType::Password)
                            .w_full()
                            .aria_label("Remote password"),
                        theme,
                    ))
                } else {
                    div().flex_1().min_w(px(0.0)).child(dialog_input_row(
                        "SSH key path (optional)",
                        Some("ssh-agent if empty"),
                        Input::new(&state.key_path_input)
                            .appearance(false)
                            .w_full()
                            .aria_label("SSH private key path"),
                        theme,
                    ))
                }),
        )
        .child(
            div()
                .id("remote-save-profile-checkbox")
                .role(Role::CheckBox)
                .aria_label("Save connection to sidebar (without password)")
                .aria_toggled(if save_profile {
                    Toggled::True
                } else {
                    Toggled::False
                })
                .track_focus(&save_handle)
                .focus_visible(move |style| a11y::focus_ring_style(theme, style))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(4.0))
                .py(px(4.0))
                .rounded(RADIUS_SM)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.bg_hover()))
                .on_click(cx.listener(|explorer, _, _, cx| {
                    explorer.toggle_remote_dialog_save_profile(cx);
                }))
                .child(
                    div()
                        .w(px(16.0))
                        .h(px(16.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(RADIUS_SM)
                        .border_1()
                        .border_color(if save_profile {
                            theme.accent_border()
                        } else {
                            theme.border_strong()
                        })
                        .bg(if save_profile {
                            theme.accent_effective()
                        } else {
                            theme.bg_input()
                        })
                        .text_size(FONT_XS)
                        .text_color(theme.text_on_accent())
                        .child(if save_profile { "✓" } else { "" }),
                )
                .child(
                    div()
                        .text_size(FONT_XS)
                        .text_color(theme.text_secondary())
                        .child("Save profile to Sidebar (host, port, user only — no password)"),
                ),
        );

    if let Some(err) = state.error_message.as_ref() {
        card = card.child(
            div()
                .id("remote-connect-error")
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
                        id: "remote-connect-cancel".into(),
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
                        explorer.close_remote_connect_dialog(window, cx);
                    }),
                )
                .track_focus(&cancel_handle)
                .focus_visible(move |style| a11y::focus_ring_style(theme, style)),
            )
            .child(
                fluent_action_button(
                    ActionButtonProps {
                        id: "remote-connect-submit".into(),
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
                        min_width: px(92.0),
                    },
                    theme,
                    cx.listener(|explorer, _, window, cx| {
                        explorer.submit_remote_connect_dialog(window, cx);
                    }),
                )
                .track_focus(&connect_handle)
                .focus_visible(move |style| a11y::focus_ring_style(theme, style)),
            ),
    );

    let overlay = div()
        .id("remote-connect-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui_kit::hsla(0.0, 0.0, 0.0, 0.45))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|explorer, _, window, cx| {
                explorer.close_remote_connect_dialog(window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|explorer, _, window, cx| {
                explorer.close_remote_connect_dialog(window, cx);
                cx.stop_propagation();
            }),
        )
        .child(card);

    Some(deferred(overlay).with_priority(REMOTE_DIALOG_LAYER))
}

fn protocol_chip(
    id: &'static str,
    label: &'static str,
    selected: bool,
    focus_handle: gpui_kit::FocusHandle,
    theme: OnyxTheme,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .track_focus(&focus_handle)
        .focus_visible(move |style| a11y::focus_ring_style(theme, style))
        .h(px(28.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(RADIUS_SM)
        .border_1()
        .border_color(if selected {
            theme.accent_border()
        } else {
            theme.border_subtle()
        })
        .bg(if selected {
            theme.accent_subtle()
        } else {
            theme.bg_input()
        })
        .cursor_pointer()
        .hover(move |s| if !selected { s.bg(theme.bg_hover()) } else { s })
        .child(
            div()
                .text_size(FONT_SM)
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if selected {
                    theme.text_primary()
                } else {
                    theme.text_secondary()
                })
                .child(label),
        )
}
