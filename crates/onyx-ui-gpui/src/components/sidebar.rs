//! Sidebar with real Windows Shell icons, Favorites, Quick Access, and Drives with capacity bars.

use crate::components::tooltip::with_tooltip;
use crate::components::{ClickHandler, MouseMoveHandler};
use crate::explorer::{OnyxExplorer, same_path};
use crate::icons::{OnyxGlyph, RECYCLE_BIN_ICON_PREFIX, path_icon_key, render_glyph};
use crate::theme::{FONT_SM, FONT_XS, OnyxTheme, RADIUS_LG, RADIUS_PILL, RADIUS_SM};
use gpui_kit::{
    Context, ExternalPaths, FontWeight, ImageSource, InteractiveElement, IntoElement, MouseButton,
    ParentElement, RenderImage, Role, StatefulInteractiveElement, Styled, div, img,
    prelude::FluentBuilder, px, relative,
};
use onyx_config::{
    SIDEBAR_GROUP_CLOUD, SIDEBAR_GROUP_DRIVES, SIDEBAR_GROUP_FAVORITES, SIDEBAR_GROUP_LINUX,
    SIDEBAR_GROUP_NETWORK, SIDEBAR_GROUP_QUICK_ACCESS, SIDEBAR_GROUP_REMOTE, SIDEBAR_GROUP_TAGS,
};
use onyx_core::{
    DriveInfo, DriveKind, FileTag, KnownFolderKind, RemoteVirtualPath, format_bytes,
    normalize_display_path,
};
use onyx_windows::NetworkConnection;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// Renders the collapsible, resizable sidebar with smooth `200ms` slide width & opacity.
pub fn render_sidebar(
    view: &OnyxExplorer,
    width: f32,
    opacity: f32,
    cx: &mut Context<OnyxExplorer>,
) -> Option<impl IntoElement> {
    if width < 1.0 {
        return None;
    }

    let theme = view.theme;
    let current = view.current_path();

    // Home item
    let home_active = !view.home_path.as_os_str().is_empty() && same_path(current, &view.home_path);
    let home_target = view.home_path.clone();
    let home_drop_hover = view.drag_hover_is(&view.home_path);
    let home_hover_target = view.home_path.clone();
    let home_external_drop = view.home_path.clone();
    let home_row = sidebar_nav_row(
        "sidebar-home".into(),
        "Home",
        OnyxGlyph::Home,
        None,
        home_active,
        false,
        theme,
        cx.listener(move |explorer, _, _, cx| {
            explorer.navigate_to(home_target.clone(), cx);
        }),
        None,
        home_drop_hover,
        Some(Box::new(cx.listener(move |explorer, _, _, cx| {
            explorer.set_drop_hover(
                crate::components::drag_drop::DropTarget::Directory(home_hover_target.clone()),
                cx,
            );
        }))),
        Some(home_external_drop),
        cx,
    );

    // Favorites section
    let fav_collapsed = view.is_sidebar_group_collapsed(SIDEBAR_GROUP_FAVORITES);
    let mut fav_col = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(3.0))
        .child(section_header(
            "hdr-favorites",
            "Favorites",
            fav_collapsed,
            theme,
            cx.listener(|explorer, _, _, cx| {
                explorer.toggle_sidebar_group(SIDEBAR_GROUP_FAVORITES, cx);
            }),
        ));

    if !fav_collapsed {
        if view.favorites.is_empty() {
            fav_col = fav_col.child(
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .text_size(FONT_XS)
                    .text_color(theme.text_muted())
                    .child("Pin folders from the address bar"),
            );
        } else {
            for (idx, fav) in view.favorites.iter().enumerate() {
                let is_active = same_path(current, &fav.path);
                let nav_target = fav.path.clone();
                let unpin_target = fav.path.clone();
                let hover_target = fav.path.clone();
                let fav_external_drop = fav.path.clone();
                let fav_drop_hover = view.drag_hover_is(&fav.path);
                let native_icon = view.icons.get(&path_icon_key(&fav.path)).map(Arc::clone);
                fav_col = fav_col.child(sidebar_nav_row(
                    ("sidebar-fav", idx).into(),
                    &fav.name,
                    OnyxGlyph::StarFilled,
                    native_icon,
                    is_active,
                    true,
                    theme,
                    cx.listener(move |explorer, _, _, cx| {
                        explorer.navigate_to(nav_target.clone(), cx);
                    }),
                    Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                        explorer.unpin_favorite(&unpin_target, cx);
                    }))),
                    fav_drop_hover,
                    Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                        explorer.set_drop_hover(
                            crate::components::drag_drop::DropTarget::Directory(
                                hover_target.clone(),
                            ),
                            cx,
                        );
                    }))),
                    Some(fav_external_drop),
                    cx,
                ));
            }
        }
    }

    // Quick Access (Known Folders) section
    let qa_collapsed = view.is_sidebar_group_collapsed(SIDEBAR_GROUP_QUICK_ACCESS);
    let mut qa_col = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(3.0))
        .child(section_header(
            "hdr-quick-access",
            "Pinned",
            qa_collapsed,
            theme,
            cx.listener(|explorer, _, _, cx| {
                explorer.toggle_sidebar_group(SIDEBAR_GROUP_QUICK_ACCESS, cx);
            }),
        ));

    if !qa_collapsed {
        for (idx, folder) in view.known_folders.iter().enumerate() {
            if folder.kind == KnownFolderKind::Home {
                continue;
            }
            let is_active = same_path(current, &folder.path);
            let target = folder.path.clone();
            let qa_hover_target = folder.path.clone();
            let qa_external_drop = folder.path.clone();
            let qa_drop_hover = view.drag_hover_is(&folder.path);
            qa_col = qa_col.child(sidebar_nav_row(
                ("sidebar-qa", idx).into(),
                &folder.name,
                OnyxGlyph::Folder,
                None,
                is_active,
                false,
                theme,
                cx.listener(move |explorer, _, _, cx| {
                    explorer.navigate_to(target.clone(), cx);
                }),
                None,
                qa_drop_hover,
                Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                    explorer.set_drop_hover(
                        crate::components::drag_drop::DropTarget::Directory(
                            qa_hover_target.clone(),
                        ),
                        cx,
                    );
                }))),
                Some(qa_external_drop),
                cx,
            ));
        }
    }

    // Recycle Bin: a Shell namespace folder, so it sits beside the drives and not
    // among the known folders that resolve to a filesystem path.
    // The Recycle Bin has no filesystem path, so it uses the Windows stock icon
    // (one per state) instead of a shell-extracted one.
    let recycle_state = if view.recycle_bin_has_items {
        ":full"
    } else {
        ":empty"
    };
    let recycle_icon = view
        .icons
        .get(&format!("{RECYCLE_BIN_ICON_PREFIX}{recycle_state}"))
        .cloned();
    let recycle_row = sidebar_nav_row(
        "sidebar-recycle-bin".into(),
        "Recycle Bin",
        OnyxGlyph::Trash,
        recycle_icon,
        view.is_recycle_bin_mode(),
        false,
        theme,
        cx.listener(|explorer, _, _, cx| {
            explorer.open_recycle_bin(cx);
        }),
        None,
        false,
        None,
        None,
        cx,
    );
    let recycle_slot = if let Some(sweep_t) = view.ui_anim.recycle_empty_progress(Instant::now()) {
        let sweep_alpha = if sweep_t > 0.75 {
            (1.0 - (sweep_t - 0.75) / 0.25).clamp(0.0, 1.0)
        } else {
            1.0
        };
        div()
            .relative()
            .w_full()
            .overflow_hidden()
            .rounded(RADIUS_SM)
            .child(recycle_row)
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .bottom(px(0.0))
                    .w(relative(sweep_t))
                    .h(px(2.0))
                    .opacity(sweep_alpha)
                    .bg(theme.warning_text()),
            )
            .into_any_element()
    } else {
        recycle_row.into_any_element()
    };

    // Partition volumes into Local/Removable Drives, Network Shares, Cloud Storage, and Linux (WSL)
    // so each group can be expanded or collapsed independently.
    let drive_entries: Vec<(usize, &DriveInfo)> = view
        .drives
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            !matches!(
                d.kind,
                DriveKind::Cloud | DriveKind::Wsl | DriveKind::Network
            )
        })
        .collect();
    let network_drives: Vec<(usize, &DriveInfo)> = view
        .drives
        .iter()
        .enumerate()
        .filter(|(_, d)| d.kind == DriveKind::Network)
        .collect();
    let unc_connections: Vec<(usize, &NetworkConnection)> = view
        .network_connections
        .iter()
        .enumerate()
        .filter(|(_, conn)| {
            conn.local_name.is_none()
                || !network_drives
                    .iter()
                    .any(|(_, d)| same_path(&d.root, &conn.root_path()))
        })
        .collect();
    let cloud_entries: Vec<(usize, &DriveInfo)> = view
        .drives
        .iter()
        .enumerate()
        .filter(|(_, d)| d.kind == DriveKind::Cloud)
        .collect();
    let wsl_entries: Vec<(usize, &DriveInfo)> = view
        .drives
        .iter()
        .enumerate()
        .filter(|(_, d)| d.kind == DriveKind::Wsl)
        .collect();

    // Drives section
    let drives_collapsed = view.is_sidebar_group_collapsed(SIDEBAR_GROUP_DRIVES);
    let mut drives_col =
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(6.0))
            .child(section_header(
                "hdr-drives",
                "Drives",
                drives_collapsed,
                theme,
                cx.listener(|explorer, _, _, cx| {
                    explorer.toggle_sidebar_group(SIDEBAR_GROUP_DRIVES, cx);
                }),
            ));

    if !drives_collapsed {
        for (idx, drive) in drive_entries {
            drives_col = drives_col.child(render_drive_card(idx, drive, current, view, theme, cx));
        }
    }

    // Network (SMB/UNC) section with Connect button and Disconnect action per share
    let network_collapsed = view.is_sidebar_group_collapsed(SIDEBAR_GROUP_NETWORK);
    let mut network_header_row = div()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .gap(px(4.0))
        .child(div().flex_1().min_w(px(0.0)).child(section_header(
            "hdr-network",
            "Network",
            network_collapsed,
            theme,
            cx.listener(|explorer, _, _, cx| {
                explorer.toggle_sidebar_group(SIDEBAR_GROUP_NETWORK, cx);
            }),
        )))
        .child(with_tooltip(
            div()
                .id("sidebar-connect-network")
                .role(Role::Button)
                .aria_label("Connect network share")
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
                .on_click(cx.listener(|explorer, _, window, cx| {
                    cx.stop_propagation();
                    explorer.open_network_connect_dialog(window, cx);
                }))
                .child(render_glyph(OnyxGlyph::Plus, px(12.0), theme.text_muted())),
            "Connect network share / map drive",
            None,
            theme,
        ));
    let _ = &mut network_header_row;
    let mut network_col = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(6.0))
        .child(network_header_row);
    if !network_collapsed {
        for (idx, drive) in network_drives {
            let disconnect_target = drive
                .root
                .to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .to_string();
            let card = render_drive_card(idx, drive, current, view, theme, cx);
            network_col = network_col.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .w_full()
                    .gap(px(4.0))
                    .child(div().flex_1().min_w(px(0.0)).child(card))
                    .child(with_tooltip(
                        div()
                            .id(("sidebar-net-disconnect-drv", idx))
                            .role(Role::Button)
                            .aria_label(format!("Disconnect {}", drive.label))
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(22.0))
                            .h(px(22.0))
                            .flex_shrink_0()
                            .rounded(RADIUS_SM)
                            .cursor_pointer()
                            .hover(move |s| s.bg(theme.danger_bg()))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(move |explorer, _, _, cx| {
                                cx.stop_propagation();
                                explorer.disconnect_network_target(
                                    disconnect_target.clone(),
                                    false,
                                    cx,
                                );
                            }))
                            .child(render_glyph(OnyxGlyph::Close, px(11.0), theme.text_muted())),
                        "Disconnect share",
                        None,
                        theme,
                    )),
            );
        }
        for (idx, conn) in unc_connections {
            let root = conn.root_path();
            let active = same_path(current, &root);
            let icon = view.icons.get(&path_icon_key(&root)).map(Arc::clone);
            let nav_target = root.clone();
            let disconnect_target = conn
                .local_name
                .clone()
                .unwrap_or_else(|| conn.remote_path.clone());
            let unc_label = conn.display_label();
            network_col = network_col.child(sidebar_nav_row(
                ("sidebar-net-unc", idx).into(),
                &unc_label,
                OnyxGlyph::Drive,
                icon,
                active,
                true,
                theme,
                cx.listener(move |explorer, _, _, cx| {
                    explorer.navigate_to(nav_target.clone(), cx);
                }),
                Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                    explorer.disconnect_network_target(disconnect_target.clone(), false, cx);
                }))),
                view.drag_hover_is(&root),
                None,
                None,
                cx,
            ));
        }
        if view.drives.iter().all(|d| d.kind != DriveKind::Network)
            && view.network_connections.is_empty()
        {
            network_col = network_col.child(sidebar_nav_row(
                "sidebar-connect-network-empty".into(),
                "Connect to a network share…",
                OnyxGlyph::Plus,
                None,
                false,
                false,
                theme,
                cx.listener(|explorer, _, window, cx| {
                    explorer.open_network_connect_dialog(window, cx);
                }),
                None,
                false,
                None,
                None,
                cx,
            ));
        }
    }

    // Remote (FTP / SFTP) section with saved connection profiles
    let remote_collapsed = view.is_sidebar_group_collapsed(SIDEBAR_GROUP_REMOTE);
    let remote_header_row = div()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .gap(px(4.0))
        .child(div().flex_1().min_w(px(0.0)).child(section_header(
            "hdr-remote",
            "Remote",
            remote_collapsed,
            theme,
            cx.listener(|explorer, _, _, cx| {
                explorer.toggle_sidebar_group(SIDEBAR_GROUP_REMOTE, cx);
            }),
        )))
        .child(with_tooltip(
            div()
                .id("sidebar-connect-remote")
                .role(Role::Button)
                .aria_label("Connect remote server (FTP / SFTP)")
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
                .on_click(cx.listener(|explorer, _, window, cx| {
                    cx.stop_propagation();
                    explorer.open_remote_connect_dialog(window, cx);
                }))
                .child(render_glyph(OnyxGlyph::Plus, px(12.0), theme.text_muted())),
            "Connect FTP / SFTP…",
            None,
            theme,
        ));

    let mut remote_col = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(2.0))
        .child(remote_header_row);
    if !remote_collapsed {
        let active_remote_key = RemoteVirtualPath::parse(current).map(|r| r.connection_key());
        if view.config.remote_connections.is_empty() {
            remote_col = remote_col.child(sidebar_nav_row(
                "sidebar-connect-remote-empty".into(),
                "Connect to FTP / SFTP…",
                OnyxGlyph::Plus,
                None,
                false,
                false,
                theme,
                cx.listener(|explorer, _, window, cx| {
                    explorer.open_remote_connect_dialog(window, cx);
                }),
                None,
                false,
                None,
                None,
                cx,
            ));
        } else {
            for (idx, profile) in view.config.remote_connections.iter().enumerate() {
                let Some(vpath) = profile.to_virtual_path() else {
                    continue;
                };
                let target = vpath.to_path_buf();
                let active = active_remote_key
                    .as_ref()
                    .is_some_and(|key| key == &vpath.connection_key());
                let label = profile.display_label();
                remote_col = remote_col.child(sidebar_nav_row(
                    ("sidebar-remote-profile", idx).into(),
                    &label,
                    OnyxGlyph::Globe,
                    None,
                    active,
                    true,
                    theme,
                    cx.listener(move |explorer, _, _, cx| {
                        explorer.navigate_to(target.clone(), cx);
                    }),
                    Some(Box::new(cx.listener(move |explorer, _, _, cx| {
                        explorer.remove_remote_connection(idx, cx);
                    }))),
                    false,
                    None,
                    None,
                    cx,
                ));
            }
        }
    }

    // Cloud Storage section (OneDrive, iCloud, Dropbox, Google Drive, etc.)
    let cloud_col = if cloud_entries.is_empty() {
        None
    } else {
        let cloud_collapsed = view.is_sidebar_group_collapsed(SIDEBAR_GROUP_CLOUD);
        let mut col = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(6.0))
            .child(section_header(
                "hdr-cloud",
                "Cloud Storage",
                cloud_collapsed,
                theme,
                cx.listener(|explorer, _, _, cx| {
                    explorer.toggle_sidebar_group(SIDEBAR_GROUP_CLOUD, cx);
                }),
            ));
        if !cloud_collapsed {
            for (idx, drive) in cloud_entries {
                col = col.child(render_drive_card(idx, drive, current, view, theme, cx));
            }
        }
        Some(col)
    };

    // Linux (WSL) section
    let wsl_col = if wsl_entries.is_empty() {
        None
    } else {
        let wsl_collapsed = view.is_sidebar_group_collapsed(SIDEBAR_GROUP_LINUX);
        let mut col = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(6.0))
            .child(section_header(
                "hdr-linux",
                "Linux",
                wsl_collapsed,
                theme,
                cx.listener(|explorer, _, _, cx| {
                    explorer.toggle_sidebar_group(SIDEBAR_GROUP_LINUX, cx);
                }),
            ));
        if !wsl_collapsed {
            for (idx, drive) in wsl_entries {
                col = col.child(render_drive_card(idx, drive, current, view, theme, cx));
            }
        }
        Some(col)
    };

    let tags_collapsed = view.is_sidebar_group_collapsed(SIDEBAR_GROUP_TAGS);
    let active_tag = view.active_tag_filter();
    let mut tags_col = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(2.0))
        .child(section_header(
            "hdr-tags",
            "Tags",
            tags_collapsed,
            theme,
            cx.listener(|explorer, _, _, cx| {
                explorer.toggle_sidebar_group(SIDEBAR_GROUP_TAGS, cx);
            }),
        ));
    if !tags_collapsed {
        for tag in FileTag::ALL {
            let count = view.tag_count(tag);
            let is_active = active_tag == Some(tag);
            tags_col = tags_col.child(
                div()
                    .id(("sb-tag", tag as usize))
                    .role(Role::Button)
                    .aria_label(format!("Tag {}", tag.label()))
                    .aria_selected(is_active)
                    .relative()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .h(px(28.0))
                    .pl(px(12.0))
                    .pr(px(8.0))
                    .gap(px(9.0))
                    .rounded(RADIUS_PILL)
                    .border_1()
                    .border_color(if is_active {
                        theme.glass_pill_border()
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .bg(if is_active {
                        theme.glass_pill_active_fill()
                    } else {
                        gpui_kit::solid_background(gpui_kit::transparent_black())
                    })
                    .cursor_pointer()
                    .hover(move |s| {
                        if !is_active {
                            s.bg(theme.bg_hover())
                        } else {
                            s
                        }
                    })
                    .on_click(cx.listener(move |explorer, _, _, cx| {
                        explorer.open_tag_view(tag, cx);
                    }))
                    .child(
                        div()
                            .w(px(10.0))
                            .h(px(10.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(gpui_kit::rgb(tag.hex_color())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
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
                            .child(tag.label()),
                    )
                    .when(count > 0, |el| {
                        el.child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(RADIUS_SM)
                                .bg(theme.bg_badge())
                                .text_size(FONT_XS)
                                .text_color(theme.text_muted())
                                .child(count.to_string()),
                        )
                    }),
            );
        }
    }

    let mut scroll_content = div()
        .id("onyx-sidebar-scroll")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .p(px(10.0))
        .gap(px(12.0))
        .child(home_row)
        .child(fav_col)
        .child(qa_col)
        .child(recycle_slot)
        .child(drives_col)
        .child(network_col)
        .child(remote_col)
        .child(tags_col);

    if let Some(cloud) = cloud_col {
        scroll_content = scroll_content.child(cloud);
    }
    if let Some(wsl) = wsl_col {
        scroll_content = scroll_content.child(wsl);
    }

    let settings_footer = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .p(px(10.0))
        .border_t_1()
        .border_color(theme.border_subtle())
        .child(with_tooltip(
            div()
                .id("sidebar-settings-btn")
                .role(Role::Button)
                .aria_label("Settings")
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .h(px(34.0))
                .px(px(12.0))
                .rounded(RADIUS_PILL)
                .text_color(theme.text_secondary())
                .cursor_pointer()
                .hover(move |s| s.bg(theme.bg_hover()).text_color(theme.text_primary()))
                .active(move |s| s.bg(theme.bg_pressed()))
                .on_click(cx.listener(|explorer, _, window, cx| {
                    explorer.open_settings(window, cx);
                }))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(render_glyph(
                            OnyxGlyph::Settings,
                            px(15.0),
                            theme.text_secondary(),
                        ))
                        .child(
                            div()
                                .text_size(FONT_SM)
                                .text_color(theme.text_secondary())
                                .child("Settings"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme.text_muted())
                        .child(view.theme.folder_icon_style.label()),
                ),
            "Settings",
            Some("Ctrl+,"),
            theme,
        ));

    Some(
        div()
            .id("onyx-sidebar")
            .role(Role::Navigation)
            .aria_label("Sidebar")
            .flex()
            .flex_col()
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .opacity(opacity.clamp(0.0, 1.0))
            .bg(theme.bg_sidebar_fill())
            .child(scroll_content)
            .child(settings_footer),
    )
}

fn render_drive_card(
    idx: usize,
    drive: &DriveInfo,
    current: &std::path::Path,
    view: &OnyxExplorer,
    theme: OnyxTheme,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement {
    let is_active = same_path(current, &drive.root);
    let target: PathBuf = drive.root.clone();
    let drive_hover_target: PathBuf = drive.root.clone();
    let drive_external_drop: PathBuf = drive.root.clone();
    let drive_drop_hover = view.drag_hover_is(&drive.root);
    let native_icon = view.icons.get(&path_icon_key(&drive.root)).map(Arc::clone);
    let root_display = normalize_display_path(&drive.root);
    let root_short = root_display.trim_end_matches(['\\', '/']);
    let title = match drive.kind {
        DriveKind::Cloud | DriveKind::Wsl => {
            if drive.label.trim().is_empty() {
                root_display.clone()
            } else {
                drive.label.clone()
            }
        }
        _ => {
            if drive.label.trim().is_empty() {
                let fallback = match drive.kind {
                    DriveKind::Fixed => "Local Disk",
                    DriveKind::Removable => "Removable Drive",
                    DriveKind::Network => "Network Drive",
                    DriveKind::CdRom => "CD/DVD Drive",
                    DriveKind::RamDisk => "RAM Disk",
                    DriveKind::Cloud | DriveKind::Wsl | DriveKind::Unknown => "Drive",
                };
                format!("{fallback} ({root_short})")
            } else {
                format!("{} ({root_short})", drive.label)
            }
        }
    };
    let free_label = if drive.total_bytes == 0 {
        String::new()
    } else {
        format!(
            "{} free of {}",
            format_bytes(drive.free_bytes),
            format_bytes(drive.total_bytes)
        )
    };
    let drive_label = if free_label.is_empty() {
        title.clone()
    } else {
        format!("{title}, {free_label}")
    };
    let ratio = drive.usage_ratio().clamp(0.0, 1.0);
    let bar_color: gpui_kit::Hsla = if ratio > 0.90 {
        theme.danger()
    } else if theme.dark_mode {
        gpui_kit::rgba(0xd4d4d8b3).into()
    } else {
        gpui_kit::rgba(0x47556999).into()
    };

    let icon_el = if let Some(render_img) = native_icon {
        img(ImageSource::Render(render_img))
            .w(px(20.0))
            .h(px(20.0))
            .flex_shrink_0()
            .into_any_element()
    } else {
        render_glyph(OnyxGlyph::Drive, px(18.0), theme.accent_bright()).into_any_element()
    };

    let top_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(icon_el)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(FONT_SM)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.text_primary())
                .child(title),
        );

    let mut card = div()
        .id(("sidebar-drive", idx))
        .role(Role::Button)
        .aria_label(drive_label)
        .aria_selected(is_active)
        .relative()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .px(px(10.0))
        .py(px(7.0))
        .gap(px(5.0))
        .rounded(RADIUS_LG)
        .border_1()
        .border_color(if drive_drop_hover {
            theme.accent_bright()
        } else if is_active {
            theme.glass_pill_border()
        } else {
            gpui_kit::transparent_black()
        })
        .bg(if drive_drop_hover {
            gpui_kit::solid_background(theme.accent_subtle())
        } else if is_active {
            theme.glass_pill_active_fill()
        } else {
            gpui_kit::solid_background(gpui_kit::transparent_black())
        })
        .overflow_hidden()
        .cursor_pointer()
        .hover(move |s| {
            if !is_active {
                s.bg(theme.bg_hover())
            } else {
                s
            }
        })
        .on_click(cx.listener(move |explorer, _, _, cx| {
            explorer.navigate_to(target.clone(), cx);
        }))
        .on_mouse_move(cx.listener(move |explorer, _, _, cx| {
            explorer.set_drop_hover(
                crate::components::drag_drop::DropTarget::Directory(drive_hover_target.clone()),
                cx,
            );
        }))
        .drag_over::<ExternalPaths>(move |style, _, _, _| {
            style
                .bg(theme.accent_subtle())
                .border_color(theme.accent_bright())
        })
        .on_drop(
            cx.listener(move |explorer, paths: &ExternalPaths, _window, cx| {
                cx.stop_propagation();
                explorer.handle_external_paths_drop_to(paths, drive_external_drop.clone(), cx);
            }),
        )
        .child(top_row);

    if drive.total_bytes > 0 {
        card = card.child(
            div()
                .id(("sidebar-drive-usage", idx))
                .role(Role::ProgressIndicator)
                .aria_label("Drive usage")
                .aria_numeric_value(f64::from(ratio) * 100.0)
                .aria_min_numeric_value(0.0)
                .aria_max_numeric_value(100.0)
                .w_full()
                .h(px(2.0))
                .rounded_full()
                .bg(theme.border_subtle())
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(gpui_kit::relative(ratio))
                        .rounded_full()
                        .bg(bar_color),
                ),
        );
    }

    if !free_label.is_empty() || !drive.filesystem.is_empty() {
        let mut meta_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(4.0));
        if !free_label.is_empty() {
            meta_row = meta_row.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(theme.text_muted())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(free_label.clone()),
            );
        } else {
            meta_row = meta_row.child(div().flex_1());
        }
        if !drive.filesystem.is_empty() {
            meta_row = meta_row.child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .h(px(15.0))
                    .px(px(4.0))
                    .rounded(px(3.0))
                    .bg(theme.bg_badge())
                    .text_size(px(10.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.text_muted())
                    .child(drive.filesystem.clone()),
            );
        }
        card = card.child(meta_row);
    }

    let drive_tooltip = if free_label.is_empty() {
        root_display
    } else {
        format!("{root_display} • {free_label}")
    };
    with_tooltip(card, drive_tooltip, None, theme)
}

fn section_header(
    id: &'static str,
    label: &'static str,
    collapsed: bool,
    theme: OnyxTheme,
    on_toggle: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(format!("{label} group"))
        .aria_expanded(!collapsed)
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .h(px(24.0))
        .px(px(6.0))
        .gap(px(5.0))
        .rounded(RADIUS_SM)
        .cursor_pointer()
        .hover(move |s| s.bg(theme.bg_hover()))
        .on_click(on_toggle)
        .child(render_glyph(
            if collapsed {
                OnyxGlyph::ChevronRight
            } else {
                OnyxGlyph::ChevronDown
            },
            px(12.0),
            theme.text_muted(),
        ))
        .child(
            div()
                .flex_1()
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text_muted())
                .child(label),
        )
}

#[allow(clippy::too_many_arguments)]
fn sidebar_nav_row<
    T: Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
>(
    id: gpui_kit::ElementId,
    label: &str,
    fallback_glyph: OnyxGlyph,
    native_icon: Option<Arc<RenderImage>>,
    active: bool,
    removable: bool,
    theme: OnyxTheme,
    on_click: T,
    on_remove: Option<ClickHandler>,
    drop_hover: bool,
    on_hover: Option<MouseMoveHandler>,
    external_drop_dir: Option<PathBuf>,
    cx: &mut Context<OnyxExplorer>,
) -> impl IntoElement + use<T> {
    let icon_el = if let Some(render_img) = native_icon {
        img(ImageSource::Render(render_img))
            .w(px(18.0))
            .h(px(18.0))
            .flex_shrink_0()
            .into_any_element()
    } else {
        render_glyph(fallback_glyph, px(16.0), theme.sidebar_folder_tint(active)).into_any_element()
    };

    let mut label_el = div()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(FONT_SM)
        .text_color(if active {
            theme.text_primary()
        } else {
            theme.text_secondary()
        });
    if active {
        label_el = label_el.font_weight(FontWeight::MEDIUM);
    }

    let mut row = div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.to_string())
        .aria_selected(active)
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .h(px(32.0))
        .pl(px(12.0))
        .pr(px(8.0))
        .gap(px(10.0))
        .rounded(RADIUS_PILL)
        .border_1()
        .overflow_hidden()
        .border_color(if drop_hover {
            theme.accent_bright()
        } else if active {
            theme.glass_pill_border()
        } else {
            gpui_kit::transparent_black()
        })
        .bg(if drop_hover {
            gpui_kit::solid_background(theme.accent_subtle())
        } else if active {
            theme.glass_pill_active_fill()
        } else {
            gpui_kit::solid_background(gpui_kit::transparent_black())
        })
        .cursor_pointer()
        .hover(move |s| {
            if !active {
                s.bg(theme.bg_hover()).text_color(theme.text_primary())
            } else {
                s
            }
        })
        .on_click(on_click);

    if let Some(hover_cb) = on_hover {
        row = row.on_mouse_move(move |ev, window, cx| hover_cb(ev, window, cx));
    }
    if let Some(drop_dir) = external_drop_dir {
        row = row
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style
                    .bg(theme.accent_subtle())
                    .border_color(theme.accent_bright())
            })
            .on_drop(
                cx.listener(move |explorer, paths: &ExternalPaths, _window, cx| {
                    cx.stop_propagation();
                    explorer.handle_external_paths_drop_to(paths, drop_dir.clone(), cx);
                }),
            );
    }

    row = row.child(icon_el).child(label_el.child(label.to_string()));

    if removable && let Some(remove_cb) = on_remove {
        row = row.child(with_tooltip(
            div()
                .id(format!("unpin-fav-{label}"))
                .role(Role::Button)
                .aria_label(format!("Unpin {label}"))
                .flex()
                .items_center()
                .justify_center()
                .w(px(20.0))
                .h(px(20.0))
                .rounded(RADIUS_SM)
                .opacity(0.45)
                .cursor_pointer()
                .hover(move |s| s.bg(theme.bg_pressed()).opacity(1.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |ev, window, cx| {
                    cx.stop_propagation();
                    remove_cb(ev, window, cx);
                })
                .child(render_glyph(OnyxGlyph::Close, px(12.0), theme.text_muted())),
            format!("Unpin {label}"),
            None,
            theme,
        ));
    }

    row
}
