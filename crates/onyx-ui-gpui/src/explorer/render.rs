use super::*;

impl Render for OnyxExplorer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let viewport = window.viewport_size();
        self.viewport_size = (f32::from(viewport.width), f32::from(viewport.height));

        let now = Instant::now();
        if self.step_list_scroll_for_render(now) {
            self.arm_scroll_frame(window, cx);
        }

        self.ui_anim.prune_finished(now);
        let reduced_motion = cx.reduce_motion();
        let drag_animating = self
            .drag
            .as_mut()
            .is_some_and(|drag| drag.step_ghost(now, reduced_motion));
        if self.ui_anim.is_active(now)
            || drag_animating
            || (!reduced_motion && self.is_activity_active())
        {
            self.arm_ui_anim_frame(window, cx);
        }

        let (frame_pad_left, frame_pad_right, frame_pad_bottom, layout) =
            self.workspace_frame_layout();
        let dragging_kind = self.splitter_drag.map(|drag| drag.kind);

        // Starts the shell of a panel restored as open, re-measures the grid after a resize
        // and rebuilds the cached rows when the session produced output.
        self.sync_terminal_for_render(window, cx);

        // Resolved after the sync so a fresh dock or width is what gets mounted this frame.
        let terminal_side_room =
            self.terminal_visible && self.terminal_dock.is_side() && self.terminal_panel_has_room();
        let terminal_on_left = terminal_side_room && self.terminal_dock == TerminalDock::Left;
        let terminal_on_right = terminal_side_room && self.terminal_dock == TerminalDock::Right;

        let mut workspace = div().flex().flex_row().flex_1().min_h(px(0.0)).w_full();
        if theme.is_celestial() {
            workspace = workspace
                .bg(theme.bg_workspace_frame_fill())
                .pl(px(frame_pad_left))
                .pr(px(frame_pad_right))
                .pb(px(frame_pad_bottom));
        }

        let sidebar_factor =
            self.ui_anim
                .sidebar_width_factor(self.sidebar_visible, now, reduced_motion);
        let animated_sidebar_w = if self.sidebar_visible {
            layout.sidebar_w * sidebar_factor
        } else if sidebar_factor > 0.01 {
            self.sidebar_width * sidebar_factor
        } else {
            0.0
        };
        // A side-docked panel is a column of the workspace row: before the sidebar when it is
        // docked left, after the preview pane when it is docked right. `workspace_frame_layout`
        // already handed its width (and its splitter's) back to the file panes.
        if terminal_on_left {
            if let Some(terminal_el) = terminal_panel::render_terminal_side_panel(self, window, cx)
            {
                workspace = workspace.child(terminal_el);
            }
            workspace = workspace.child(splitter::render_terminal_side_splitter(
                dragging_kind == Some(SplitterKind::TerminalSide),
                theme,
                cx,
            ));
        }
        if let Some(sidebar_el) =
            sidebar::render_sidebar(self, animated_sidebar_w, sidebar_factor, cx)
        {
            workspace = workspace.child(sidebar_el);
        }
        if self.sidebar_visible {
            workspace = workspace.child(splitter::render_splitter(
                SplitterKind::Sidebar,
                dragging_kind == Some(SplitterKind::Sidebar),
                theme,
                cx,
            ));
        }
        if self.preview_side == PreviewSide::Left {
            if let Some(preview_el) = preview_pane::render_preview_pane(self, layout.preview_w, cx)
            {
                workspace = workspace.child(preview_el);
            }
            if self.preview_visible {
                workspace = workspace.child(splitter::render_splitter(
                    SplitterKind::Preview,
                    dragging_kind == Some(SplitterKind::Preview),
                    theme,
                    cx,
                ));
            }
        }
        if self.dual_pane && self.split_orientation == SplitOrientation::Horizontal {
            let avail_h = (self.workspace_files_height() - splitter::SPLITTER_WIDTH).max(240.0);
            let max_primary_h = (avail_h - 120.0).max(120.0);
            let primary_h = (avail_h * self.pane_split_ratio).clamp(120.0, max_primary_h);
            let stacked = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .h_full()
                .child(
                    div()
                        .w_full()
                        .h(px(primary_h))
                        .flex_shrink_0()
                        .min_h(px(0.0))
                        .overflow_hidden()
                        .child(file_pane::render_file_pane(
                            self,
                            PaneId::Primary,
                            layout.primary_w,
                            cx,
                        )),
                )
                .child(splitter::render_horizontal_splitter(
                    dragging_kind == Some(SplitterKind::DualPane),
                    theme,
                    cx,
                ))
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .min_h(px(0.0))
                        .overflow_hidden()
                        .child(file_pane::render_file_pane(
                            self,
                            PaneId::Secondary,
                            layout.secondary_w,
                            cx,
                        )),
                );
            workspace = workspace.child(stacked);
        } else {
            workspace = workspace.child(file_pane::render_file_pane(
                self,
                PaneId::Primary,
                layout.primary_w,
                cx,
            ));
            if self.dual_pane {
                workspace = workspace.child(splitter::render_splitter(
                    SplitterKind::DualPane,
                    dragging_kind == Some(SplitterKind::DualPane),
                    theme,
                    cx,
                ));
                workspace = workspace.child(file_pane::render_file_pane(
                    self,
                    PaneId::Secondary,
                    layout.secondary_w,
                    cx,
                ));
            }
        }
        if self.preview_side == PreviewSide::Right {
            if self.preview_visible {
                workspace = workspace.child(splitter::render_splitter(
                    SplitterKind::Preview,
                    dragging_kind == Some(SplitterKind::Preview),
                    theme,
                    cx,
                ));
            }
            if let Some(preview_el) = preview_pane::render_preview_pane(self, layout.preview_w, cx)
            {
                workspace = workspace.child(preview_el);
            }
        }
        if terminal_on_right {
            workspace = workspace.child(splitter::render_terminal_side_splitter(
                dragging_kind == Some(SplitterKind::TerminalSide),
                theme,
                cx,
            ));
            if let Some(terminal_el) = terminal_panel::render_terminal_side_panel(self, window, cx)
            {
                workspace = workspace.child(terminal_el);
            }
        }

        let mut root = div()
            .id("onyx-root")
            .role(Role::Application)
            .aria_label("Onyx")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .track_focus(&self.focus_handle)
            .bg(theme.bg_base())
            .text_color(theme.text_primary())
            // Capture phase, so Ctrl+` toggles the dock from the file panes, the sidebar or the
            // terminal itself, before any pane claims the keystroke.
            .capture_key_down(cx.listener(|explorer, ev: &KeyDownEvent, window, cx| {
                explorer.handle_terminal_shortcut(ev, window, cx);
            }))
            // The terminal grid's pointer listeners are handed a button and a position rather
            // than the event they came from, so the modifier flags a mouse report carries are
            // tracked here, from the live keyboard. Shift is the one that matters most: it forces
            // an event to stay local, which is what keeps a selection inside `vim` possible.
            .on_modifiers_changed(cx.listener(|explorer, ev: &ModifiersChangedEvent, _, _| {
                explorer.note_terminal_pointer_modifiers(ev.modifiers);
            }))
            .on_key_down(cx.listener(|explorer, ev: &KeyDownEvent, window, cx| {
                explorer.handle_key_down(ev, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|explorer, _: &MouseDownEvent, _, cx| explorer.go_back(cx)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|explorer, _: &MouseDownEvent, _, cx| explorer.go_forward(cx)),
            )
            .on_mouse_move(cx.listener(|explorer, ev: &MouseMoveEvent, _, cx| {
                let pointer = (f32::from(ev.position.x), f32::from(ev.position.y));
                if explorer.tab_drag.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_tab_drag(pointer, cx);
                    } else {
                        explorer.end_tab_drag(cx);
                    }
                } else if explorer.column_resize.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_column_resize(pointer.0, cx);
                    } else {
                        explorer.end_column_resize(cx);
                    }
                } else if explorer.column_reorder.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_column_reorder(pointer.0, cx);
                    } else {
                        explorer.end_column_reorder(cx);
                    }
                } else if explorer.splitter_drag.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_splitter_drag(pointer.0, pointer.1, cx);
                    } else {
                        explorer.end_splitter_drag(cx);
                    }
                } else if explorer.marquee.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_marquee(pointer, cx);
                    } else {
                        explorer.end_marquee(cx);
                    }
                } else if explorer.drag.is_some() {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        explorer.update_drag(pointer, ev.modifiers.control, cx);
                    } else if !drag_drop::pointer_left_window(pointer, explorer.viewport_size) {
                        // Windows drops the button state once the pointer is
                        // outside the client area, so a missing button only ends
                        // the gesture inside the window; outside, the drag has to
                        // survive so the raw listener can hand it to the shell.
                        explorer.cancel_drag(cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|explorer, _: &MouseUpEvent, _, cx| {
                    explorer.end_tab_drag(cx);
                    explorer.end_column_resize(cx);
                    explorer.end_column_reorder(cx);
                    explorer.end_splitter_drag(cx);
                    explorer.end_marquee(cx);
                    explorer.finish_drag(cx);
                    // A terminal selection drag can end anywhere in the window, not only over
                    // the grid, so its anchor is released here too.
                    explorer.end_terminal_selection(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|explorer, _: &MouseUpEvent, _, cx| {
                    explorer.end_tab_drag(cx);
                    explorer.end_column_resize(cx);
                    explorer.end_column_reorder(cx);
                    explorer.end_splitter_drag(cx);
                    explorer.end_marquee(cx);
                    explorer.finish_drag(cx);
                    explorer.end_terminal_selection(cx);
                }),
            )
            .on_drop(cx.listener(|explorer, paths: &ExternalPaths, _window, cx| {
                explorer.handle_external_paths_drop(paths, cx);
            }))
            .child(tab_bar::render_tab_bar(self, window, cx))
            .child(nav_bar::render_nav_bar(self, window, cx))
            .child(toolbar::render_toolbar(self, window, cx))
            .child(workspace);

        // The bottom dock sits between the workspace row and the status bar: the splitter
        // takes the resize drag, the panel paints the grid, and `workspace_files_height`
        // already handed the file panes' height back to fit them. A window too short to give
        // the dock its minimum height mounts neither, so no stray splitter floats over the
        // status bar.
        if self.terminal_dock == TerminalDock::Bottom && self.terminal_panel_has_room() {
            root = root.child(splitter::render_terminal_splitter(
                dragging_kind == Some(SplitterKind::Terminal),
                theme,
                cx,
            ));
            if let Some(terminal_element) = terminal_panel::render_terminal_panel(self, window, cx)
            {
                root = root.child(terminal_element);
            }
        }

        root = root
            .child(status_bar::render_status_bar(self, cx))
            // Only there to register the pointer listener that turns a drag
            // leaving the window into a native OLE drag. It must have bounds
            // (GPUI does not paint a zero-sized element, and the listener is
            // registered in the paint callback), so it is a one-pixel strip along
            // the top edge that no interactive element relies on.
            .child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .w_full()
                    .h(px(1.0))
                    .child(external_drag_watcher(cx)),
            );

        if let Some(suggestions_overlay) = nav_bar::render_address_suggestions_overlay(self, cx) {
            root = root.child(suggestions_overlay);
        }
        if let Some(quick_look_overlay) = preview_pane::render_quick_look_modal(self, cx) {
            root = root.child(quick_look_overlay);
        }
        if let Some(dialog) = self.conflict_dialog.as_mut()
            && dialog.needs_focus
        {
            dialog.needs_focus = false;
            let initial_slot = usize::from(dialog.has_multiple_conflicts());
            a11y::open_modal(self, ModalSurface::Conflict, initial_slot, window, cx);
        }

        if let Some(progress_toast) = overlays::render_operation_progress_toast(self, cx) {
            root = root.child(progress_toast);
        } else if let Some(report_toast) = overlays::render_operation_report_toast(self, cx) {
            root = root.child(report_toast);
        }
        if self.prompt_state.is_none()
            && self.active_operation.is_none()
            && let Some((archive_path, extract_dest)) = self.pending_archive_password_prompt.take()
        {
            let name = archive_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("archive.7z")
                .to_string();
            self.open_prompt(
                PromptKind::ArchivePassword {
                    archive_path,
                    extract_dest,
                },
                "Archive password required",
                &format!("Enter the password for '{name}' (kept in memory only)."),
                "",
                "Unlock",
                window,
                cx,
            );
        }
        if let Some(prompt_dialog) = overlays::render_prompt_dialog(self, cx) {
            root = root.child(prompt_dialog);
        }
        if let Some(network_dialog) = network_dialog::render_network_connect_dialog(self, cx) {
            root = root.child(network_dialog);
        }
        if let Some(remote_dialog) = remote_dialog::render_remote_connect_dialog(self, cx) {
            root = root.child(remote_dialog);
        }
        if let Some(conflict_dialog) = overlays::render_conflict_dialog(self, cx) {
            root = root.child(conflict_dialog);
        }
        if let Some(context_overlay) = context_menu::render_context_menu_overlay(self, window, cx) {
            root = root.child(context_overlay);
        }
        if let Some(palette_overlay) = command_palette::render_command_palette(self, cx) {
            root = root.child(palette_overlay);
        }
        if let Some(archive_element) = archive_overlay::render_archive_overlay(self, window, cx) {
            root = root.child(archive_element);
        }
        if let Some(settings_element) = settings_overlay::render_settings_overlay(self, window, cx)
        {
            root = root.child(settings_element);
        }
        if let Some(undo_history_element) = overlays::render_undo_history_overlay(self, cx) {
            root = root.child(undo_history_element);
        }
        if let Some(batch_rename_element) =
            batch_rename_overlay::render_batch_rename_overlay(self, window, cx)
        {
            root = root.child(batch_rename_element);
        }
        // The terminal panel's own menu is mounted here, not in the panel: the dock can be
        // short, and a deferred overlay is not clipped by the panel's `overflow_hidden`.
        if let Some(terminal_menu) = terminal_panel::render_terminal_context_menu(self, cx) {
            root = root.child(terminal_menu);
        }
        if let Some(marquee_box) = selection::render_marquee_overlay(self) {
            root = root.child(marquee_box);
        }
        if let Some(ghost) = drag_drop::render_drag_ghost(self, now) {
            root = root.child(ghost);
        }
        if let Some(tuck) = drag_drop::render_drop_tuck(self, now) {
            root = root.child(tuck);
        }
        if let Some(pill) = drag_drop::render_action_feedback_pill(self, now) {
            root = root.child(pill);
        }
        if let Some(tab_ghost) = tab_bar::render_tab_drag_ghost(self) {
            root = root.child(tab_ghost);
        }

        root
    }
}
