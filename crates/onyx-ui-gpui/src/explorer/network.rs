use super::*;

impl OnyxExplorer {
    // ---- Network Shares (SMB/UNC) Connect & Disconnect ----

    pub fn open_network_connect_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prev) = self.network_connect_dialog.take() {
            prev.password_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        self.context_menu = None;
        self.prompt_state = None;
        self.settings_open = false;

        let used_letters: HashSet<char> = self
            .drives
            .iter()
            .filter_map(|d| d.root.to_str())
            .filter_map(|s| s.chars().next())
            .map(|c| c.to_ascii_uppercase())
            .collect();
        let available_letters: Vec<char> =
            ('D'..='Z').filter(|c| !used_letters.contains(c)).collect();

        let unc_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r"\\server\share")
                .default_value("")
        });
        let username_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(r"DOMAIN\user (optional)")
                .default_value("")
        });
        let password_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx)
                .placeholder("Password (optional)")
                .default_value("");
            state.set_masked(true, window, cx);
            state
        });
        let enter_sub = cx.subscribe_in(&unc_input, window, |explorer, _, ev, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                explorer.submit_network_connect_dialog(window, cx);
            }
        });
        let pass_enter_sub =
            cx.subscribe_in(&password_input, window, |explorer, _, ev, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    explorer.submit_network_connect_dialog(window, cx);
                }
            });

        self.network_connect_generation = self.network_connect_generation.next();
        self.network_connect_dialog = Some(NetworkConnectDialogState {
            unc_input: unc_input.clone(),
            drive_letter: None,
            available_letters,
            username_input,
            password_input,
            persistent: false,
            connecting: false,
            error_message: None,
            _subs: vec![enter_sub, pass_enter_sub],
        });
        a11y::open_modal(self, ModalSurface::NetworkConnect, 0, window, cx);
        unc_input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub fn close_network_connect_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.network_connect_generation = self.network_connect_generation.next();
        if let Some(state) = self.network_connect_dialog.take() {
            state.password_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            a11y::close_modal(self, ModalSurface::NetworkConnect, window, cx);
            cx.notify();
        }
    }

    pub fn cycle_network_dialog_drive_letter(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.network_connect_dialog.as_mut() else {
            return;
        };
        if state.available_letters.is_empty() {
            state.drive_letter = None;
            state.persistent = false;
            cx.notify();
            return;
        }
        state.drive_letter = match state.drive_letter {
            None => state.available_letters.last().copied(),
            Some(cur) => {
                let pos = state
                    .available_letters
                    .iter()
                    .position(|c| *c == cur)
                    .unwrap_or(0);
                if pos == 0 {
                    None
                } else {
                    Some(state.available_letters[pos - 1])
                }
            }
        };
        if state.drive_letter.is_none() {
            state.persistent = false;
        }
        cx.notify();
    }

    pub fn toggle_network_dialog_persistent(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.network_connect_dialog.as_mut() else {
            return;
        };
        if state.drive_letter.is_none() {
            state.persistent = false;
        } else {
            state.persistent = !state.persistent;
        }
        cx.notify();
    }

    pub fn submit_network_connect_dialog(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.network_connect_dialog.as_mut() else {
            return;
        };
        if state.connecting {
            return;
        }
        let remote_path = state.unc_input.read(cx).value().to_string();
        let username_raw = state.username_input.read(cx).value().to_string();
        let password_raw = state.password_input.read(cx).value().to_string();
        let local_drive = state.drive_letter;
        let persistent = state.persistent && local_drive.is_some();

        let username = {
            let trimmed = username_raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        let password = if password_raw.is_empty() {
            None
        } else {
            Some(password_raw)
        };

        state.connecting = true;
        state.error_message = None;
        self.network_connect_generation = self.network_connect_generation.next();
        let req_gen = self.network_connect_generation;

        let req = ConnectShareRequest {
            remote_path,
            local_drive,
            username,
            password,
            persistent,
            interactive: false,
        };
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = connect_network_share(req);
            let _ = tx.send(res);
        });
        cx.notify();

        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = cx.update_window(window_handle, |_, window, cx| {
                let _ = this.update(cx, |explorer, cx| {
                    if explorer.network_connect_generation != req_gen
                        || explorer.network_connect_dialog.is_none()
                    {
                        return;
                    }
                    match result {
                        Ok(conn) => {
                            let target_root = conn.root_path();
                            let label = conn.display_label();
                            explorer.close_network_connect_dialog(window, cx);
                            explorer.refresh_network_state(cx);
                            explorer.navigate_to(target_root, cx);
                            explorer.status_message = Some(format!("Connected {label}."));
                            cx.notify();
                        }
                        Err(err) => {
                            if let Some(dialog) = explorer.network_connect_dialog.as_mut() {
                                dialog.connecting = false;
                                dialog.error_message = Some(err.to_string());
                            }
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }

    pub fn disconnect_network_target(
        &mut self,
        target: String,
        update_profile: bool,
        cx: &mut Context<Self>,
    ) {
        self.network_disconnect_generation = self.network_disconnect_generation.next();
        let req_gen = self.network_disconnect_generation;
        let runtime = Arc::clone(&self.runtime);
        let target_clone = target.clone();
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let res = disconnect_network_share(&target_clone, update_profile, false);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                if explorer.network_disconnect_generation != req_gen {
                    return;
                }
                match result {
                    Ok(()) => {
                        explorer.invalidate_path_caches(Path::new(&target));
                        let prefix = normalize_folder_key(Path::new(&target));
                        let home = explorer.home_path.clone();
                        let primary_cur = normalize_folder_key(explorer.current_path());
                        if !explorer.is_recycle_bin_mode()
                            && is_same_or_under_normalized(&primary_cur, &prefix)
                        {
                            explorer.load_directory(home.clone(), true, true, cx);
                        }
                        let sec_cur = normalize_folder_key(&explorer.secondary.path);
                        if explorer.dual_pane && is_same_or_under_normalized(&sec_cur, &prefix) {
                            explorer.load_secondary_directory(home, true, true, cx);
                        }
                        explorer.refresh_network_state(cx);
                        explorer.status_message = Some(format!("Disconnected {target}."));
                    }
                    Err(err) => {
                        explorer.status_message = Some(format!("Disconnect failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn refresh_network_state(&mut self, cx: &mut Context<Self>) {
        let icon_cache_path = self
            .config_store
            .dir()
            .join("cache")
            .join("sidebar_icons.bin");
        let runtime = Arc::clone(&self.runtime);
        let (tx, rx) = oneshot::channel();
        runtime.spawn_blocking(move || {
            let drives = enumerate_drives();
            let connections = enumerate_network_connections().unwrap_or_default();
            let mut icons = Vec::with_capacity(drives.len() + connections.len());
            let mut disk_cache = SidebarIconStore::load(&icon_cache_path);
            let mut dirty = false;
            for drive in &drives {
                let key = path_icon_key(&drive.root);
                let icon = extract_drive_icon_rgba(&drive.root, drive.kind);
                if let Some(ref rgba) = icon
                    && disk_cache.put(
                        key.clone(),
                        RgbaImageData::new(rgba.width, rgba.height, rgba.pixels.clone()),
                    )
                {
                    dirty = true;
                }
                icons.push((key, icon));
            }
            for conn in &connections {
                let root = conn.root_path();
                let key = path_icon_key(&root);
                if !icons.iter().any(|(k, _)| k == &key) {
                    let icon = extract_drive_icon_rgba(&root, onyx_core::DriveKind::Network);
                    icons.push((key, icon));
                }
            }
            if dirty {
                let _ = disk_cache.save();
            }
            let _ = tx.send((drives, connections, icons));
        });
        cx.spawn(async move |this, cx| {
            let Ok((drives, connections, icons)) = rx.await else {
                return;
            };
            let _ = this.update(cx, |explorer, cx| {
                explorer.drives = drives;
                explorer.network_connections = connections;
                explorer.icons.insert_batch(icons);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_show_hidden(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.show_hidden == value {
            return;
        }
        self.show_hidden = value;
        self.config.show_hidden = value;
        self.persist_config();
        self.reload_panes_after_listing_change(cx);
        cx.notify();
    }

    pub fn set_show_system(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.config.show_system == value {
            return;
        }
        self.config.show_system = value;
        self.persist_config();
        self.reload_panes_after_listing_change(cx);
        cx.notify();
    }

    pub fn set_preview_visible(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.preview_visible == value {
            return;
        }
        self.preview_visible = value;
        self.config.show_preview_pane = value;
        self.persist_config();
        self.update_preview(cx);
        cx.notify();
    }

    pub fn set_dual_pane_default(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.config.dual_pane_default == value {
            return;
        }
        self.config.dual_pane_default = value;
        self.persist_config();
        cx.notify();
    }

    pub fn toggle_flatten_mode(&mut self, cx: &mut Context<Self>) {
        if self.list_mode != ListMode::Browse || self.is_recycle_bin_mode() {
            self.list_mode = ListMode::Browse;
        }
        self.flatten_mode = !self.flatten_mode;
        self.flatten_truncated = false;
        self.status_message = Some(if self.flatten_mode {
            "Flattening subfolders...".to_string()
        } else {
            "Flattened view off".to_string()
        });
        let path = self.current_path().to_path_buf();
        self.load_directory(path, false, !self.flatten_mode, cx);
    }

    pub fn set_extension_filter(&mut self, ext: Option<String>, cx: &mut Context<Self>) {
        let normalized = ext.and_then(|raw| {
            let trimmed = raw.trim().trim_start_matches('.').to_ascii_lowercase();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });
        if self.extension_filter == normalized {
            return;
        }
        self.extension_filter = normalized;
        // The filtered rows are built on a worker; the selection is restored by path when they
        // land, so a chip click no longer clones and sorts the folder on the UI thread.
        self.request_view_refresh_now(cx);
        cx.notify();
    }

    #[must_use]
    pub(crate) fn available_extension_chips(&self, pane: PaneId) -> Vec<(String, usize)> {
        let source = match pane {
            PaneId::Primary => &self.all_entries,
            PaneId::Secondary => &self.secondary.all_entries,
        };
        let mut counts: HashMap<String, usize> = HashMap::new();
        for entry in source.iter() {
            if entry.is_dir() {
                continue;
            }
            if let Some(ext) = entry.extension.as_deref().map(str::trim)
                && !ext.is_empty()
            {
                *counts.entry(ext.to_ascii_lowercase()).or_insert(0) += 1;
            }
        }
        let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(8);
        ranked
    }

    #[must_use]
    pub(crate) fn entry_flattened_rel_dir(
        &self,
        pane: PaneId,
        entry: &FileEntry,
    ) -> Option<String> {
        if pane != PaneId::Primary || !self.flatten_mode {
            return None;
        }
        let root = self.current_path();
        let parent = entry.path.parent()?;
        if same_path(parent, root) {
            return None;
        }
        if let Ok(rel) = parent.strip_prefix(root) {
            let display = rel.to_string_lossy().into_owned();
            if !display.is_empty() {
                return Some(display);
            }
        }
        let root_norm = normalize_display_path(root);
        let parent_norm = normalize_display_path(parent);
        if let Some(rest) = strip_prefix_ignore_ascii_case(&parent_norm, &root_norm) {
            let trimmed = rest.trim_start_matches(['\\', '/']);
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }

    pub fn set_default_terminal(&mut self, value: &str, cx: &mut Context<Self>) {
        self.config.set_default_terminal(value);
        self.persist_config();
        cx.notify();
    }

    pub fn add_excluded_index_dir(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.config.add_excluded_index_dir(path) {
            self.persist_config();
            self.restart_indexer(cx);
            cx.notify();
        }
    }

    pub fn remove_excluded_index_dir(&mut self, path: &Path, cx: &mut Context<Self>) {
        if self.config.remove_excluded_index_dir(path) {
            self.persist_config();
            self.restart_indexer(cx);
            cx.notify();
        }
    }

    pub fn clear_excluded_index_dirs(&mut self, cx: &mut Context<Self>) {
        if self.config.excluded_index_dirs.is_empty() {
            return;
        }
        self.config.excluded_index_dirs.clear();
        self.persist_config();
        self.restart_indexer(cx);
        cx.notify();
    }

    /// Re-opens the index worker with the current exclusions and rebuilds the
    /// open folder, so new exclusion rules apply to the watcher and the index.
    pub(super) fn restart_indexer(&mut self, cx: &mut Context<Self>) {
        if !self.indexed_search {
            return;
        }
        self.ensure_index_started(cx);
        if let Some(index) = &self.index {
            index.disable();
        }
        self.search_index = None;
        self.search_engine = UnifiedSearchEngine::live_only();
        self.index_status = IndexStatus::Opening;
        if let Some(index) = &self.index {
            index.enable(self.index_roots(), self.config.excluded_index_dirs.clone());
        }
        self.request_index_build(self.index_roots(), cx);
        cx.notify();
    }

    pub(super) fn reload_panes_after_listing_change(&mut self, cx: &mut Context<Self>) {
        let path = self.current_path().to_path_buf();
        self.directories.invalidate(&path);
        self.load_directory(path, false, false, cx);
        if self.dual_pane {
            let secondary = self.secondary.path.clone();
            self.directories.invalidate(&secondary);
            self.load_secondary_directory(secondary, false, false, cx);
        }
    }
}
