use super::*;

impl OnyxExplorer {
    // ---- Command Palette & Settings overlays (Stage 3A) ----

    /// Reports whether a blocking overlay owns the keyboard right now.
    #[must_use]
    /// Modal surface that currently owns the keyboard, in key-routing order.
    pub(crate) fn active_modal_surface(&self) -> Option<ModalSurface> {
        if self.context_menu.is_some() {
            Some(ModalSurface::ContextMenu)
        } else if self.conflict_dialog.is_some() {
            Some(ModalSurface::Conflict)
        } else if self.network_connect_dialog.is_some() {
            Some(ModalSurface::NetworkConnect)
        } else if self.remote_connect_dialog.is_some() {
            Some(ModalSurface::RemoteConnect)
        } else if self.prompt_state.is_some() {
            Some(ModalSurface::Prompt)
        } else if self.command_palette.is_some() {
            Some(ModalSurface::Palette)
        } else if self.archive.is_some() {
            Some(ModalSurface::Archive)
        } else if self.settings_open {
            Some(ModalSurface::Settings)
        } else if self.undo_history_open {
            Some(ModalSurface::UndoHistory)
        } else if self.quick_look_open {
            Some(ModalSurface::QuickLook)
        } else {
            None
        }
    }

    pub fn overlay_open(&self) -> bool {
        self.command_palette.is_some()
            || self.settings_open
            || self.undo_history_open
            || self.batch_rename.is_some()
            || self.network_connect_dialog.is_some()
            || self.remote_connect_dialog.is_some()
            || self.prompt_state.is_some()
            || self.archive_is_open()
            || self.conflict_dialog.is_some()
    }

    pub fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.prompt_state = None;
        self.settings_open = false;
        self.undo_history_open = false;
        self.batch_rename = None;
        self.quick_look_open = false;
        a11y::remember_modal_focus(self, ModalSurface::Palette, window, cx);
        let palette_input = self.ensure_palette_input(window, cx);
        palette_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.command_palette = Some(CommandPaletteState::new(palette_input));
        self.ui_anim.trigger_modal_open();
        cx.notify();
    }

    pub fn close_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut palette) = self.command_palette.take() {
            // A palette file search dies with the modal that asked for it.
            palette.search.cancel();
            a11y::close_modal(self, ModalSurface::Palette, window, cx);
            cx.notify();
        }
    }

    pub fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.command_palette.is_some() {
            self.close_command_palette(window, cx);
        } else {
            self.open_command_palette(window, cx);
        }
    }

    pub(super) fn on_palette_query_changed(&mut self, query: String, cx: &mut Context<Self>) {
        let mode = {
            let Some(palette) = self.command_palette.as_mut() else {
                return;
            };
            palette.filter.set_query(query);
            palette_mode(&palette.filter.query)
        };
        match mode {
            PaletteMode::Files => {
                let text = self
                    .command_palette
                    .as_ref()
                    .map_or_else(String::new, |palette| {
                        file_search_query(&palette.filter.query).to_string()
                    });
                self.start_palette_search(text, cx);
            }
            PaletteMode::Commands => {
                if let Some(palette) = self.command_palette.as_mut() {
                    palette.search.cancel();
                }
                cx.notify();
            }
        }
    }

    /// Runs the indexed file search of the palette's `?` mode. Every keystroke
    /// restarts the run under a new generation, so stale hits never render.
    pub(super) fn start_palette_search(&mut self, text: String, cx: &mut Context<Self>) {
        if !self.indexed_search {
            if let Some(palette) = self.command_palette.as_mut() {
                palette.search.fail(
                    "Indexed search is off. Use the `index` command to enable it.".to_string(),
                );
            }
            cx.notify();
            return;
        }
        let Some(palette) = self.command_palette.as_mut() else {
            return;
        };
        if text.trim().is_empty() {
            palette.search.cancel();
            cx.notify();
            return;
        }
        let (generation, cancel) = palette.search.run.restart(text.clone());
        palette.search.hits.clear();
        palette.search.selected = 0;
        let root = self.current_path().to_path_buf();
        let engine = self.search_engine.clone();
        let query = SearchQuery {
            text,
            include_hidden: self.show_hidden,
            use_index: self.search_index.is_some(),
            ..SearchQuery::default()
        };
        let (tx, mut rx) = mpsc::channel(search_index::STREAM_EVENT_CHANNEL_CAPACITY);
        let worker_cancel = cancel.clone();
        self.runtime.spawn(async move {
            search_index::run_query_streaming(
                engine,
                generation,
                root,
                query,
                worker_cancel,
                true,
                tx,
            )
            .await;
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                let keep_going = this
                    .update(cx, |explorer, cx| {
                        explorer.handle_palette_search_event(event, cx)
                    })
                    .unwrap_or(false);
                if !keep_going {
                    cancel.cancel();
                    break;
                }
            }
        })
        .detach();
        self.ensure_led_animation(cx);
        cx.notify();
    }

    pub(super) fn handle_palette_search_event(
        &mut self,
        event: SearchStreamEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let show_system = self.config.show_system;
        let Some(palette) = self.command_palette.as_mut() else {
            return false;
        };
        match event {
            SearchStreamEvent::Batch {
                generation,
                results,
            } => {
                let Some(hits) = palette.search.run.accept_batch(generation, results) else {
                    return false;
                };
                let filtered: Vec<FileEntry> = hits
                    .into_iter()
                    .filter(|entry| show_system || !entry.attributes.system)
                    .collect();
                if !filtered.is_empty() {
                    palette.search.append_hits(filtered);
                }
                cx.notify();
                true
            }
            SearchStreamEvent::Finished {
                generation,
                outcome,
            } => {
                if !palette.search.run.finish_stream(generation, outcome) {
                    return false;
                }
                cx.notify();
                false
            }
        }
    }

    pub(super) fn palette_selected_id(&self) -> Option<&'static str> {
        self.command_palette
            .as_ref()
            .and_then(|palette| palette.filter.selected_id())
    }

    pub fn palette_move_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(palette) = self.command_palette.as_mut() else {
            return;
        };
        if palette_mode(&palette.filter.query) == PaletteMode::Files {
            palette.search.move_focus(delta);
        } else {
            palette.filter.move_focus(delta);
        }
        cx.notify();
    }

    /// Enter in the palette: runs the focused command, or opens the focused hit.
    pub fn activate_palette_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let files_mode = self
            .command_palette
            .as_ref()
            .is_some_and(|palette| palette_mode(&palette.filter.query) == PaletteMode::Files);
        if files_mode {
            let hit = self
                .command_palette
                .as_ref()
                .and_then(|palette| palette.search.selected_hit().cloned());
            self.close_command_palette(window, cx);
            if let Some(entry) = hit {
                self.reveal_entry(entry, window, cx);
            }
        } else if let Some(id) = self.palette_selected_id() {
            self.run_palette_command(id, window, cx);
        }
    }

    /// Closes the palette and runs the command with `id`.
    /// Opens the palette file hit at `index`, used by mouse clicks on a row.
    pub fn open_palette_hit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(palette) = self.command_palette.as_mut() {
            palette.search.selected = index;
        }
        self.activate_palette_selection(window, cx);
    }

    pub fn run_palette_command(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.close_command_palette(window, cx);
        match id {
            "settings" => self.open_settings(window, cx),
            "quit" => self.quit_app(cx),
            "new-tab" => self.new_pane_tab(self.active_pane, cx),
            "close-tab" => {
                if self.dual_pane && self.active_pane == PaneId::Secondary {
                    if let Some(tab) = self.secondary.tabs.active_tab() {
                        self.close_pane_tab(PaneId::Secondary, tab.id, cx);
                    }
                } else {
                    self.close_tab(None, cx);
                }
            }
            "move-tab-pane" => self.move_tab_to_other_pane(None, cx),
            "refresh" => self.refresh(cx),
            "up" => self.go_up(cx),
            "go-home" => self.navigate_known_folder(KnownFolderKind::Home, cx),
            "go-downloads" => self.navigate_known_folder(KnownFolderKind::Downloads, cx),
            "go-desktop" => self.navigate_known_folder(KnownFolderKind::Desktop, cx),
            "go-documents" => self.navigate_known_folder(KnownFolderKind::Documents, cx),
            "go-top" => self.jump_selection_edge(false, cx),
            "go-bottom" => self.jump_selection_edge(true, cx),
            "favorite" => self.toggle_favorite(cx),
            "quick-look" => self.toggle_quick_look(window, cx),
            "theme" => self.toggle_theme(window, cx),
            "cycle-density" => {
                let next = match self.config.ui_density {
                    UiDensity::Compact => UiDensity::Cozy,
                    UiDensity::Cozy => UiDensity::Comfortable,
                    UiDensity::Comfortable => UiDensity::Compact,
                };
                self.set_ui_density(next, cx);
            }
            "create-sample-theme" => self.create_sample_theme_and_open(window, cx),
            "view-mode" => self.toggle_view_mode(cx),
            "group-by" => self.cycle_group_by(cx),
            "hidden" => self.set_show_hidden(!self.show_hidden, cx),
            "system-files" => self.set_show_system(!self.config.show_system, cx),
            "sidebar" => self.toggle_sidebar(cx),
            "dual" => self.toggle_dual_pane(cx),
            "split-orientation" => self.toggle_split_orientation(cx),
            "layout-focus" => self.apply_builtin_layout_preset("focus", cx),
            "layout-dual-vertical" => self.apply_builtin_layout_preset("dual-vertical", cx),
            "layout-dual-horizontal" => self.apply_builtin_layout_preset("dual-horizontal", cx),
            "layout-save-preset" => self.save_current_layout_preset(cx),
            "swap-panes" => self.swap_panes(cx),
            "preview" => self.set_preview_visible(!self.preview_visible, cx),
            "preview-side" => self.toggle_preview_side(cx),
            "folder-sizes" => {
                let next = match self.folder_size_mode {
                    FolderSizeMode::Auto => FolderSizeMode::OnDemand,
                    FolderSizeMode::OnDemand => FolderSizeMode::Off,
                    FolderSizeMode::Off => FolderSizeMode::Auto,
                };
                self.set_folder_size_mode(next, cx);
            }
            "toggle-flatten" => self.toggle_flatten_mode(cx),
            "calculate-folder-sizes" => self.calculate_folder_sizes_now(cx),
            "trim-memory" => {
                self.trim_idle_memory(true, cx);
                self.status_message = Some("Trimmed idle memory and caches.".to_string());
                cx.notify();
            }
            "new-folder" => self.prompt_new_folder(window, cx),
            "new-file" => self.prompt_new_file(window, cx),
            "rename" => self.prompt_rename(window, cx),
            "batch-rename" => self.open_batch_rename(window, cx),
            "duplicate" => self.duplicate_selection(cx),
            "copy" => self.copy_selection(cx),
            "cut" => self.cut_selection(cx),
            "paste" => self.paste(cx),
            "recycle" => self.recycle_selection(cx),
            "undo" => self.undo(cx),
            "redo" => self.redo(cx),
            "undo-history" => self.open_undo_history(window, cx),
            "toggle-win-e-intercept" => {
                self.set_win_e_intercept(!self.is_win_e_intercept_enabled, cx);
            }
            "restore-windows-explorer" => self.restore_windows_explorer_defaults(cx),
            "copy-path" => self.copy_active_path(cx),
            "properties" => self.show_properties(cx),
            "terminal" => self.open_terminal(cx),
            "terminal-panel" => self.toggle_terminal_panel(window, cx),
            "terminal-dock-bottom" => self.dock_terminal_panel(TerminalDock::Bottom, window, cx),
            "terminal-dock-left" => self.dock_terminal_panel(TerminalDock::Left, window, cx),
            "terminal-dock-right" => self.dock_terminal_panel(TerminalDock::Right, window, cx),
            "terminal-restart" => self.restart_terminal_shell(cx),
            "terminal-font-larger" => self.zoom_terminal_font(1, cx),
            "terminal-font-smaller" => self.zoom_terminal_font(-1, cx),
            "terminal-font-reset" => self.reset_terminal_font_size(cx),
            "open-in-antigravity" => self.open_active_directory_in_app_id("antigravity", cx),
            "open-in-vscode" => self.open_active_directory_in_app_id("vscode", cx),
            "open-in-zed" => self.open_active_directory_in_app_id("zed", cx),
            "open-in-explorer" => self.open_active_directory_in_app_id("explorer", cx),
            "reset-layout" => self.reset_layout(cx),
            "reset-folder-view" => self.reset_folder_view_in(self.active_pane, cx),
            "collapse-all-tree" => self.collapse_all_tree_folders(cx),
            "connect-network" => self.open_network_connect_dialog(window, cx),
            "connect-remote" => self.open_remote_connect_dialog(window, cx),
            "compress-zip" => self.compress_selection_to_zip(cx),
            "compress-7z" => self.compress_selection_to_7z(cx),
            "extract-here" => self.extract_selected_archive(cx),
            "extract-to-folder" => self.extract_selection_to_folder(cx),
            "browse-archive" => self.browse_selected_archive(window, cx),
            "tag-red" => self.toggle_tag_on_selection(FileTag::Red, cx),
            "tag-orange" => self.toggle_tag_on_selection(FileTag::Orange, cx),
            "tag-yellow" => self.toggle_tag_on_selection(FileTag::Yellow, cx),
            "tag-green" => self.toggle_tag_on_selection(FileTag::Green, cx),
            "tag-blue" => self.toggle_tag_on_selection(FileTag::Blue, cx),
            "tag-purple" => self.toggle_tag_on_selection(FileTag::Purple, cx),
            "tag-gray" => self.toggle_tag_on_selection(FileTag::Gray, cx),
            "tag-clear" => self.clear_tags_on_selection(cx),
            "index" => self.toggle_indexed_search(cx),
            "index-rebuild" => self.rebuild_index(cx),
            _ => {}
        }
    }

    /// Copies the active directory or the selected item's path to the clipboard.
    pub fn copy_active_path(&mut self, cx: &mut Context<Self>) {
        let path = self
            .selected_entry()
            .map_or_else(|| self.active_directory(), |entry| entry.path.clone());
        cx.write_to_clipboard(ClipboardItem::new_string(normalize_display_path(&path)));
        self.status_message = Some("Copied path to clipboard.".to_string());
        cx.notify();
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_command_palette(window, cx);
        self.context_menu = None;
        self.prompt_state = None;
        self.batch_rename = None;
        self.quick_look_open = false;
        self.undo_history_open = false;
        self.settings_open = true;
        self.ui_anim.trigger_modal_open();
        // Start on the first settings control; the header close affordances are
        // reachable with Shift+Tab.
        a11y::open_modal(self, ModalSurface::Settings, 2, window, cx);
        let themes_dir = themes_dir_for(self.config_store.dir());
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let _ = tx.send((
                discover_custom_themes(&themes_dir),
                onyx_windows::is_default_file_manager(),
                onyx_windows::is_win_e_intercept_enabled(),
                onyx_windows::is_launch_at_startup(),
            ));
        });
        cx.spawn(async move |this, cx| {
            if let Ok((themes, is_default, is_win_e, launch_at_startup)) = rx.await {
                let _ = this.update(cx, |explorer, cx| {
                    explorer.custom_themes = themes;
                    if explorer.is_default_file_manager != is_default {
                        explorer.is_default_file_manager = is_default;
                    }
                    if explorer.is_win_e_intercept_enabled != is_win_e {
                        explorer.is_win_e_intercept_enabled = is_win_e;
                    }
                    if explorer.launch_at_startup != launch_at_startup {
                        explorer.launch_at_startup = launch_at_startup;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.settings_open = false;
            self.capturing_hotkey_for = None;
            a11y::close_modal(self, ModalSurface::Settings, window, cx);
            cx.notify();
        }
    }

    pub fn toggle_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open {
            self.close_settings(window, cx);
        } else {
            self.open_settings(window, cx);
        }
    }

    // ---- Settings setters (apply immediately, persist atomically) ----

    pub fn set_theme_mode(&mut self, mode: ThemeMode, window: &mut Window, cx: &mut Context<Self>) {
        self.config.theme = mode;
        self.config.custom_theme = None;
        self.theme.custom_colors = None;
        self.theme.dark_mode = settings_overlay::resolve_dark_mode(mode);
        self.theme.oled_mode = settings_overlay::resolve_oled_mode(mode);
        self.theme.palette = crate::theme::palette_for_mode(mode);
        if let Some(rgb_val) = self
            .config
            .accent_hex
            .as_deref()
            .and_then(crate::theme::parse_accent_hex)
        {
            self.theme.accent_rgb = rgb_val;
        } else if self.theme.is_celestial() {
            self.theme.accent_rgb = OnyxTheme::from_palette(self.theme.palette).accent_rgb;
        } else {
            let runtime = Arc::clone(&self.runtime);
            let (tx, rx) = oneshot::channel();
            runtime.spawn_blocking(move || {
                let _ = tx.send(crate::theme::resolve_theme_accent_rgb(mode, None));
            });
            cx.spawn(async move |this, cx| {
                if let Ok(rgb_val) = rx.await {
                    let _ = this.update(cx, |explorer, cx| {
                        if explorer.config.accent_hex.is_none() && explorer.config.theme == mode {
                            explorer.theme.accent_rgb = rgb_val;
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
        self.theme.sync_gpui_theme(Some(window), cx);
        self.persist_config();
        cx.notify();
    }

    pub fn set_custom_theme(
        &mut self,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target_id) = id else {
            self.set_theme_mode(self.config.theme, window, cx);
            return;
        };
        let themes_dir = themes_dir_for(self.config_store.dir());
        let theme_mode = self.config.theme;
        let accent_hex = self.config.accent_hex.clone();
        let window_handle = self.window_handle;
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let themes = discover_custom_themes(&themes_dir);
            let fallback_accent =
                crate::theme::resolve_theme_accent_rgb(theme_mode, accent_hex.as_deref());
            let _ = tx.send((themes, fallback_accent));
        });
        cx.spawn(async move |this, cx| {
            let Ok((themes, fallback_accent)) = rx.await else {
                return;
            };
            let _ = cx.update_window(window_handle, |_, window, cx| {
                let _ = this.update(cx, |explorer, cx| {
                    explorer.custom_themes = themes;
                    let Some(entry) = explorer
                        .custom_themes
                        .iter()
                        .find(|t| t.id.eq_ignore_ascii_case(&target_id))
                        .cloned()
                    else {
                        explorer.status_message = Some(format!("Theme '{target_id}' not found."));
                        cx.notify();
                        return;
                    };
                    explorer.config.custom_theme = Some(entry.id.clone());
                    explorer.theme = explorer
                        .theme
                        .with_custom_colors(entry.colors, fallback_accent);
                    explorer.theme.sync_gpui_theme(Some(window), cx);
                    explorer.persist_config();
                    explorer.status_message = Some(format!("Applied theme: {}", entry.name));
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub fn create_sample_theme_and_open(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let themes_dir = themes_dir_for(self.config_store.dir());
        let themes_dir_for_nav = themes_dir.clone();
        let theme_mode = self.config.theme;
        let accent_hex = self.config.accent_hex.clone();
        let active_pane = self.active_pane;
        let window_handle = self.window_handle;
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = write_sample_custom_theme(&themes_dir).map(|_| {
                let themes = discover_custom_themes(&themes_dir);
                let fallback_accent =
                    crate::theme::resolve_theme_accent_rgb(theme_mode, accent_hex.as_deref());
                (themes, fallback_accent)
            });
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else {
                return;
            };
            match res {
                Ok((themes, fallback_accent)) => {
                    let _ = cx.update_window(window_handle, |_, window, cx| {
                        let _ = this.update(cx, |explorer, cx| {
                            explorer.custom_themes = themes;
                            if let Some(entry) = explorer
                                .custom_themes
                                .iter()
                                .find(|t| t.id.eq_ignore_ascii_case("nord-night"))
                                .cloned()
                            {
                                explorer.config.custom_theme = Some(entry.id.clone());
                                explorer.theme = explorer
                                    .theme
                                    .with_custom_colors(entry.colors, fallback_accent);
                                explorer.theme.sync_gpui_theme(Some(window), cx);
                                explorer.persist_config();
                                explorer.status_message =
                                    Some(format!("Applied theme: {}", entry.name));
                            } else {
                                explorer.status_message =
                                    Some("Theme 'nord-night' not found.".to_string());
                            }
                            explorer.navigate_pane(active_pane, themes_dir_for_nav, cx);
                            cx.notify();
                        });
                    });
                }
                Err(err) => {
                    let _ = this.update(cx, |explorer, cx| {
                        explorer.status_message =
                            Some(format!("Failed to write sample theme: {err}"));
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    pub fn set_settings_tab(&mut self, tab: settings_overlay::SettingsTab, cx: &mut Context<Self>) {
        if self.settings_tab != tab {
            self.settings_tab = tab;
            self.capturing_hotkey_for = None;
            cx.notify();
        }
    }

    pub fn set_ui_density(&mut self, density: UiDensity, cx: &mut Context<Self>) {
        if self.config.ui_density == density {
            return;
        }
        self.config.ui_density = density;
        self.persist_config();
        let max_p = self.list_scroll_max(PaneId::Primary);
        self.list_scroll.set_max(max_p);
        let max_s = self.list_scroll_max(PaneId::Secondary);
        self.secondary.list_scroll.set_max(max_s);
        self.status_message = Some(format!("Row density: {}", density.label()));
        cx.notify();
    }

    pub fn set_folder_icon_color(
        &mut self,
        color: onyx_core::FolderIconColor,
        cx: &mut Context<Self>,
    ) {
        if self.theme.resolved_folder_icon_color() == color {
            return;
        }
        self.config.folder_icon_color = Some(color);
        self.theme.folder_icon_color = Some(color);
        self.persist_config();
        cx.notify();
    }

    pub fn set_simple_folder_icons(&mut self, simple: bool, cx: &mut Context<Self>) {
        if self.config.simple_folder_icons == simple && self.theme.simple_folder_icons == simple {
            return;
        }
        self.config.simple_folder_icons = simple;
        self.theme.simple_folder_icons = simple;
        self.persist_config();
        cx.notify();
    }

    pub fn set_accent_hex(&mut self, accent_hex: Option<String>, cx: &mut Context<Self>) {
        self.config.accent_hex = accent_hex.clone();
        self.persist_config();
        if let Some(hex) = accent_hex {
            if let Some(rgb_val) = crate::theme::parse_accent_hex(&hex) {
                self.theme.accent_rgb = rgb_val;
            }
            cx.notify();
            return;
        }
        let active_mode = self.config.theme;
        if self.theme.is_celestial() {
            self.theme.accent_rgb = OnyxTheme::from_palette(self.theme.palette).accent_rgb;
            cx.notify();
            return;
        }
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let _ = tx.send(crate::theme::resolve_theme_accent_rgb(active_mode, None));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(rgb_val) = rx.await {
                let _ = this.update(cx, |explorer, cx| {
                    if explorer.config.accent_hex.is_none() && explorer.config.theme == active_mode
                    {
                        explorer.theme.accent_rgb = rgb_val;
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub fn set_default_file_manager(&mut self, enable: bool, cx: &mut Context<Self>) {
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = onyx_windows::set_default_file_manager(enable);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                match result {
                    Ok(()) => {
                        explorer.is_default_file_manager = enable;
                        explorer.status_message = Some(if enable {
                            "Onyx registered as default file manager.".to_string()
                        } else {
                            "Restored Windows File Explorer as default.".to_string()
                        });
                    }
                    Err(err) => {
                        explorer.status_message =
                            Some(format!("Failed to update default file manager: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_win_e_intercept(&mut self, enable: bool, cx: &mut Context<Self>) {
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = onyx_windows::set_win_e_intercept(enable);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                match result {
                    Ok(()) => {
                        explorer.is_win_e_intercept_enabled = enable;
                        explorer.status_message = Some(if enable {
                            "Win+E will now launch Onyx.".to_string()
                        } else {
                            "Restored Win+E to Windows File Explorer.".to_string()
                        });
                    }
                    Err(err) => {
                        explorer.status_message =
                            Some(format!("Failed to update Win+E intercept: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn restore_windows_explorer_defaults(&mut self, cx: &mut Context<Self>) {
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = onyx_windows::restore_windows_explorer_defaults();
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                match result {
                    Ok(()) => {
                        explorer.is_default_file_manager = false;
                        explorer.is_win_e_intercept_enabled = false;
                        explorer.status_message = Some(
                            "Restored Windows File Explorer defaults (folders & Win+E)."
                                .to_string(),
                        );
                    }
                    Err(err) => {
                        explorer.status_message = Some(format!(
                            "Failed to restore Windows Explorer defaults: {err}"
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_verify_transfers(&mut self, enable: bool, cx: &mut Context<Self>) {
        if self.config.verify_transfers == enable {
            return;
        }
        self.config.verify_transfers = enable;
        self.persist_config();
        self.status_message = Some(if enable {
            "Transfers will be verified byte-for-byte after copying.".to_string()
        } else {
            "Byte-for-byte transfer verification disabled.".to_string()
        });
        cx.notify();
    }

    /// Turns the follow-the-folder `cd` on or off.
    ///
    /// Turning it off drops any folder the panel was holding back, so nothing is written after
    /// the user opted out.
    pub fn set_terminal_follow_folder(&mut self, enable: bool, cx: &mut Context<Self>) {
        if self.config.terminal_follow_folder == enable {
            return;
        }
        self.config.terminal_follow_folder = enable;
        if !enable {
            self.clear_pending_terminal_cwd();
        }
        self.persist_config();
        self.status_message = Some(if enable {
            "The terminal follows its original tab.".to_string()
        } else {
            "The terminal keeps its current folder.".to_string()
        });
        cx.notify();
    }

    pub fn set_keep_running_in_background(&mut self, enable: bool, cx: &mut Context<Self>) {
        if self.config.keep_running_in_background == enable {
            return;
        }
        self.config.keep_running_in_background = enable;
        if !enable {
            self.background_tray_active = false;
        }
        self.persist_config();
        if self.is_primary_window {
            if enable && !self.deferred_started {
                self.start_deferred_subsystems(cx);
            }
            self.sync_tray_icon(cx);
        }
        self.status_message = Some(if enable {
            "Onyx will stay warm in the system tray when closed.".to_string()
        } else {
            "Closing the Onyx window will exit the application.".to_string()
        });
        cx.notify();
    }

    pub fn set_launch_at_startup(&mut self, enable: bool, cx: &mut Context<Self>) {
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = onyx_windows::set_launch_at_startup(enable);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                match result {
                    Ok(()) => {
                        explorer.launch_at_startup = enable;
                        explorer.config.launch_at_startup = enable;
                        explorer.persist_config();
                        explorer.status_message = Some(if enable {
                            "Onyx will launch silently in the tray at Windows sign-in.".to_string()
                        } else {
                            "Removed Onyx from Windows startup.".to_string()
                        });
                    }
                    Err(err) => {
                        explorer.status_message =
                            Some(format!("Failed to update Windows startup entry: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_grid_size(&mut self, size: GridSize, cx: &mut Context<Self>) {
        let pane = self.active_pane;
        let current = self.pane_grid_size(pane);
        if current == size {
            return;
        }
        let prev_px = current.thumbnail_px();
        match pane {
            PaneId::Primary => self.grid_size = size,
            PaneId::Secondary => self.secondary.grid_size = size,
        }
        self.record_folder_override_in(pane);
        self.persist_session();
        if self.pane_view_mode(pane) == ViewMode::Grid && size.thumbnail_px() > prev_px {
            self.thumbnails.clear();
            self.queue_thumbnails(cx);
        }
        cx.notify();
    }

    pub fn step_grid_size(&mut self, delta: i32, cx: &mut Context<Self>) {
        let cur = self.pane_grid_size(self.active_pane);
        let next = if delta > 0 {
            cur.step_up()
        } else if delta < 0 {
            cur.step_down()
        } else {
            cur
        };
        self.set_grid_size(next, cx);
    }

    pub fn step_grid_size_from_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.pane_view_mode(self.active_pane) != ViewMode::Grid {
            return;
        }
        let delta = wheel_pixels(&event.delta, 16.0);
        if delta.abs() < f32::EPSILON {
            return;
        }
        if delta < 0.0 {
            self.step_grid_size(1, cx);
        } else {
            self.step_grid_size(-1, cx);
        }
    }

    pub fn set_default_grid_size(&mut self, size: GridSize, cx: &mut Context<Self>) {
        if self.config.grid_size == size {
            return;
        }
        let prev_px = self.config.grid_size.thumbnail_px();
        self.config.grid_size = size;
        self.persist_config();
        let primary_path = self.current_path().to_path_buf();
        if !self.pane_has_folder_override(PaneId::Primary) {
            self.apply_resolved_view_for(PaneId::Primary, &primary_path);
        }
        let sec_path = self.secondary.path.clone();
        if !self.pane_has_folder_override(PaneId::Secondary) {
            self.apply_resolved_view_for(PaneId::Secondary, &sec_path);
        }
        if size.thumbnail_px() > prev_px
            && (self.pane_view_mode(PaneId::Primary) == ViewMode::Grid
                || (self.dual_pane && self.pane_view_mode(PaneId::Secondary) == ViewMode::Grid))
        {
            self.thumbnails.clear();
            self.queue_thumbnails(cx);
        }
        cx.notify();
    }

    pub fn set_default_view(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.config.default_view = mode;
        self.persist_config();
        let primary_path = self.current_path().to_path_buf();
        if !self.pane_has_folder_override(PaneId::Primary) {
            self.apply_resolved_view_for(PaneId::Primary, &primary_path);
        }
        let sec_path = self.secondary.path.clone();
        if !self.pane_has_folder_override(PaneId::Secondary) {
            self.apply_resolved_view_for(PaneId::Secondary, &sec_path);
        }
        // The rows of the new default view are installed by the worker; the selection is
        // restored by path and the thumbnails follow from the completion.
        self.request_view_refresh_now(cx);
        if self.pane_view_mode(PaneId::Primary) == ViewMode::Grid
            || (self.dual_pane && self.pane_view_mode(PaneId::Secondary) == ViewMode::Grid)
        {
            self.queue_thumbnails(cx);
        } else {
            self.thumbnail_cancel.cancel();
        }
        cx.notify();
    }
}
